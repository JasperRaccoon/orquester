//! `FastifyInstance`: an app, or one of its scopes (`fastify.js`, `lib/pluginOverride.js`, `lib/server.js`).
use crate::boot::{Boot, Kind, RegisterOptions, Registration, plugin};
use crate::content_type::{ParseAs, Parsers, Pattern, RawBody, SharedParsers};
use crate::context::Context;
use crate::errors::*;
use crate::find_my_way::{HTTP_METHODS, Router, RouterOptions};
use crate::hooks::*;
use crate::logger::Fields;
use crate::proxy_addr::{TrustFn, TrustProxy};
use crate::route::METHODS;
use crate::static_files::Statics;
use crate::websocket::{WebSockets, forward_upgrades};
use crate::{Body, Level, Logger, LoggerOptions, Payload, Reply, Request, Route, RouteOptions, lifecycle};
use rt::http::{IncomingMessage, Server, ServerOptions, ServerResponse, status_text};
use rt::net::{Address, ListenOptions};
use rt::stream::Readable;
use rt::{Deferred, Error, Promise, Result, spawn, time};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use ws::{WebSocket, WebSocketServer};

/// `Fastify(options)`: `FastifyOptions { trust_proxy: "127.0.0.1".into(), ..Default::default() }`.
#[derive(Clone)]
pub struct FastifyOptions {
    /// `None` (`logger: false`) logs nothing.
    pub logger: Option<LoggerOptions>,
    /// Whose `x-forwarded-*` headers are believed.
    pub trust_proxy: TrustProxy,
    /// Bytes of a JSON, text or buffer body: 1048576 by default.
    pub body_limit: i64,
    /// UTF-16 units of one path parameter: 100 by default. A longer one does not match.
    pub max_param_length: usize,
    /// False makes paths match in any case.
    pub case_sensitive: bool,
    pub ignore_trailing_slash: bool,
    pub ignore_duplicate_slashes: bool,
    /// `;` ends the path as `?` does: true by default, as in fastify 4.
    pub use_semicolon_delimiter: bool,
    /// No "incoming request" and "request completed" lines.
    pub disable_request_logging: bool,
    /// The header a request's id is taken from: `request-id` by default, never when `None`.
    pub request_id_header: Option<String>,
    /// How long an idle connection waits for another request: 72000 ms by default.
    pub keep_alive_timeout: i64,
    /// How long a connection may be silent: 0, for ever, by default.
    pub connection_timeout: i64,
    /// How long a whole request may take to arrive: 0, for ever, by default.
    pub request_timeout: i64,
    /// How long a plugin, an `onReady` or a `preClose` hook may take: 10000 ms by default, 0 for ever.
    pub plugin_timeout: i64,
    /// `http`: what the server is made with. The two timeouts above win over its own.
    pub http: ServerOptions,
}
impl Default for FastifyOptions {
    fn default() -> Self {
        Self {
            logger: None,
            trust_proxy: TrustProxy::None,
            body_limit: 1_048_576,
            max_param_length: 100,
            case_sensitive: true,
            ignore_trailing_slash: false,
            ignore_duplicate_slashes: false,
            use_semicolon_delimiter: true,
            disable_request_logging: false,
            request_id_header: Some("request-id".into()),
            keep_alive_timeout: 72_000,
            connection_timeout: 0,
            request_timeout: 0,
            plugin_timeout: 10_000,
            http: ServerOptions::default(),
        }
    }
}

/// `addContentTypeParser`'s second argument.
#[derive(Clone, Copy, Debug, Default)]
pub struct ParserOptions {
    /// The stream itself by default.
    pub parse_as: ParseAs,
    /// The app's when `None`; not counted for a stream.
    pub body_limit: Option<i64>,
}
impl ParserOptions {
    /// `{ parseAs: "string" }`.
    pub fn string() -> Self {
        Self { parse_as: ParseAs::String, body_limit: None }
    }
    /// `{ parseAs: "buffer" }`.
    pub fn buffer() -> Self {
        Self { parse_as: ParseAs::Buffer, body_limit: None }
    }
}

/// `setReplySerializer`'s: `(payload, statusCode)`.
pub type ReplySerializer = Rc<dyn Fn(&Value, i64) -> Result<String>>;
/// `onRegister`: `(scope, options)`, before the plugin of a new scope runs.
pub type RegisterHook = Rc<dyn Fn(&Fastify, &RegisterOptions)>;
/// A not-found handler's context; a later handler for the same prefix takes its place.
pub(crate) type Slot = Rc<RefCell<Rc<Context>>>;

/// What an app has once, whatever the scope.
pub(crate) struct App {
    pub options: FastifyOptions,
    pub router: RefCell<Router<Rc<Context>>>,
    pub not_found_router: RefCell<Router<Slot>>,
    pub log: Logger,
    pub boot: Boot,
    pub closing: Cell<bool>,
    /// The last not-found handler set: it answers a malformed path no route takes.
    pub bad_url_handler: RefCell<Option<Handler>>,
    pub websockets: WebSockets,
    pub statics: Statics,
    started: Cell<bool>,
    listening: Cell<bool>,
    server: Server,
    secondary: RefCell<Vec<Server>>,
    trust: Option<TrustFn>,
    last_id: Cell<u32>,
    ready: RefCell<Option<Promise<Result<()>>>>,
    closed: RefCell<Option<Promise<Result<()>>>>,
    on_close: RefCell<Vec<(Fastify, AppHook)>>,
}
impl App {
    /// `getGenReqId`: the header's, or the next of `req-1`, `req-2`, … in base 36.
    pub fn request_id(&self, raw: &IncomingMessage) -> String {
        let given = self.options.request_id_header.as_ref().and_then(|h| raw.header(&h.to_lowercase()));
        given.filter(|id| !id.is_empty()).unwrap_or_else(|| {
            let n = self.last_id.get().wrapping_add(1) & 0x7fff_ffff;
            self.last_id.set(n);
            format!("req-{}", rt::num::to_string_radix(f64::from(n), 36))
        })
    }
}

#[derive(Clone, Default)]
struct Hooks {
    life: LifecycleHooks,
    on_route: Vec<RouteHook>,
    on_register: Vec<RegisterHook>,
    on_ready: Vec<AppHook>,
    on_listen: Vec<AppHook>,
    pre_close: Vec<AppHook>,
}
pub(crate) struct Scope {
    pub app: Rc<App>,
    parent: Option<Fastify>,
    children: RefCell<Vec<Fastify>>,
    prefix: String,
    log_level: Option<Level>,
    hooks: RefCell<Hooks>,
    /// Its own; its parent's otherwise.
    error_handler: RefCell<Option<Rc<ErrorHandler>>>,
    reply_serializer: RefCell<Option<ReplySerializer>>,
    parsers: SharedParsers,
    decorations: RefCell<Vec<String>>,
    /// A scope with a prefix may have a not-found handler of its own.
    own_not_found: bool,
    can_set_not_found: Cell<Option<bool>>,
    not_found: RefCell<Option<Slot>>,
}

/// `FastifyInstance`; clones are the same scope. What is declared wrong (a path twice, a hook after start) fails
/// `ready`, `listen` and `inject`: JavaScript throws it where it is written.
#[derive(Clone)]
pub struct Fastify(pub(crate) Rc<Scope>);
impl std::fmt::Debug for Fastify {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Fastify({:?})", self.0.prefix)
    }
}
impl Default for Fastify {
    /// `Fastify()`.
    fn default() -> Self {
        Self::new(FastifyOptions::default())
    }
}

macro_rules! shorthands {
    ($($(#[$doc:meta])* $name:ident $with:ident $method:literal;)*) => {$(
        $(#[$doc])*
        pub fn $name<F, R>(&self, path: &str, f: impl Fn(Request, Reply) -> F + 'static) -> &Self
        where
            F: Future<Output = Result<R>> + 'static,
            R: Into<Payload> + 'static,
        {
            self.$with(path, RouteOptions::default(), f)
        }
        /// The same, with options: `(path, options, handler)`.
        pub fn $with<F, R>(&self, path: &str, options: RouteOptions, f: impl Fn(Request, Reply) -> F + 'static) -> &Self
        where
            F: Future<Output = Result<R>> + 'static,
            R: Into<Payload> + 'static,
        {
            self.route(Route { method: vec![$method.into()], url: path.into(), handler: Some(handler(f)), options, ..Default::default() })
        }
    )*};
}
/// Hooks with a handler's arguments. They wait for the plugins declared before them, and reach the scopes made by then.
macro_rules! hooks {
    ($($(#[$doc:meta])* $name:ident;)*) => {$(
        $(#[$doc])*
        pub fn $name<F, R>(&self, f: impl Fn(Request, Reply) -> F + 'static) -> &Self
        where
            F: Future<Output = Result<R>> + 'static,
            R: Into<Payload> + 'static,
        {
            let hook = handler(f);
            self.add_hook(move |h| h.life.$name.push(hook.clone()))
        }
    )*};
}
/// What a hook that may change a value returns: the new one, or `None` or `()` to keep it.
pub trait Changed<T> {
    #[doc(hidden)]
    fn changed(self) -> Option<T>;
}
impl<T> Changed<T> for () {
    fn changed(self) -> Option<T> {
        None
    }
}
impl<T, U: Into<T>> Changed<T> for Option<U> {
    fn changed(self) -> Option<T> {
        self.map(Into::into)
    }
}

impl Fastify {
    /// `Fastify(options)`.
    pub fn new(options: FastifyOptions) -> Self {
        let main = RouterOptions {
            ignore_trailing_slash: options.ignore_trailing_slash,
            ignore_duplicate_slashes: options.ignore_duplicate_slashes,
            max_param_length: options.max_param_length,
            case_sensitive: options.case_sensitive,
            use_semicolon_delimiter: options.use_semicolon_delimiter,
        };
        let log = options.logger.clone().map_or_else(Logger::none, Logger::new);
        let (trust, wrong) = match options.trust_proxy.compile() {
            Ok(t) => (t, None),
            Err(e) => (None, Some(e)),
        };
        let app = App {
            router: RefCell::new(Router::new(main)),
            not_found_router: RefCell::new(Router::new(RouterOptions::default())),
            log,
            boot: Boot::new(options.plugin_timeout),
            closing: Cell::new(false),
            bad_url_handler: RefCell::default(),
            websockets: WebSockets::default(),
            statics: Statics::default(),
            started: Cell::new(false),
            listening: Cell::new(false),
            server: make_server(&options),
            secondary: RefCell::default(),
            trust,
            last_id: Cell::new(0),
            ready: RefCell::default(),
            closed: RefCell::default(),
            on_close: RefCell::default(),
            options,
        };
        let func: ErrorHandlerFn = Rc::new(|e, request, reply| Box::pin(async move { crate::reply::default_error_handler(&e, &request, &reply) }));
        let this = Self(Rc::new(Scope {
            parent: None,
            children: RefCell::default(),
            prefix: String::new(),
            log_level: None,
            hooks: RefCell::default(),
            error_handler: RefCell::new(Some(Rc::new(ErrorHandler { func, parent: None }))),
            reply_serializer: RefCell::default(),
            parsers: Rc::new(RefCell::new(Parsers::new(app.options.body_limit))),
            decorations: RefCell::default(),
            own_not_found: true,
            can_set_not_found: Cell::new(Some(true)),
            not_found: RefCell::default(),
            app: Rc::new(app),
        }));
        let shared = this.shared();
        shared.boot.set_root(&this);
        if let Some(e) = wrong {
            this.failed(e);
        }
        let logs = !shared.options.disable_request_logging;
        let basic: Handler = Rc::new(move |request, reply| Box::pin(async move { lifecycle::basic_404(logs, &request, &reply) }));
        let done = this.declare_not_found(RouteOptions::default(), basic);
        this.recorded(done);
        this.serve(&shared.server);
        this
    }
    /// A scope for a plugin: it has what its parent has so far, and keeps what is added to it.
    pub(crate) fn scope(&self, options: &RegisterOptions) -> Result<Self> {
        let old = &*self.0;
        let prefix = match options.prefix.as_deref().unwrap_or_default() {
            "" => old.prefix.clone(),
            p if old.prefix.ends_with('/') => format!("{}{}", old.prefix, p.strip_prefix('/').unwrap_or(p)),
            p if p.starts_with('/') => format!("{}{p}", old.prefix),
            p => format!("{}/{p}", old.prefix),
        };
        let own_not_found = options.prefix.as_ref().is_some_and(|p| !p.is_empty());
        let hooks = Hooks { on_ready: vec![], on_listen: vec![], pre_close: vec![], ..old.hooks.borrow().clone() };
        let made = Self(Rc::new(Scope {
            app: old.app.clone(),
            parent: Some(self.clone()),
            children: RefCell::default(),
            prefix,
            log_level: options.log_level.or(old.log_level),
            hooks: RefCell::new(hooks),
            error_handler: RefCell::default(),
            reply_serializer: RefCell::default(),
            parsers: Rc::new(RefCell::new(old.parsers.borrow().clone())),
            decorations: RefCell::default(),
            own_not_found,
            can_set_not_found: Cell::new(own_not_found.then_some(true)),
            not_found: RefCell::default(),
        }));
        old.children.borrow_mut().push(made.clone());
        let hooks = made.0.hooks.borrow().on_register.clone();
        hooks.iter().for_each(|h| h(&made, options));
        Ok(made)
    }
    pub(crate) fn shared(&self) -> &App {
        &self.0.app
    }
    /// `a === b`: the same scope.
    pub fn is_same(&self, other: &Fastify) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    /// Its own value, or the nearest one of the scopes around it.
    fn inherited<T>(&self, own: impl Fn(&Scope) -> Option<T>) -> Option<T> {
        std::iter::successors(Some(self), |s| s.0.parent.as_ref()).find_map(|s| own(&s.0))
    }

    /// `app.log`.
    pub fn log(&self) -> &Logger {
        &self.shared().log
    }
    /// `app.server`: Node's own server.
    pub fn server(&self) -> &Server {
        &self.shared().server
    }
    /// `app.prefix`: the scope's, with those around it.
    pub fn prefix(&self) -> &str {
        &self.0.prefix
    }
    /// `app.addresses()`: where it listens; `localhost` may be two.
    pub fn addresses(&self) -> Vec<Address> {
        let others = self.shared().secondary.borrow().clone();
        others.iter().chain([self.server()]).filter_map(Server::address).collect()
    }
    /// `app.listeningOrigin`: `http://127.0.0.1:3000`, or the socket's path.
    pub fn listening_origin(&self) -> Option<String> {
        self.addresses().last().map(origin)
    }
    /// `app.websocketServer`, once the websocket plugin loaded.
    pub fn websocket_server(&self) -> Option<WebSocketServer> {
        self.shared().websockets.server()
    }
    pub(crate) fn log_level(&self) -> Option<Level> {
        self.0.log_level
    }
    pub(crate) fn parsers(&self) -> SharedParsers {
        self.0.parsers.clone()
    }
    pub(crate) fn hooks(&self) -> LifecycleHooks {
        self.0.hooks.borrow().life.clone()
    }
    pub(crate) fn route_hooks(&self) -> Vec<RouteHook> {
        self.0.hooks.borrow().on_route.clone()
    }
    pub(crate) fn trust(&self) -> Option<TrustFn> {
        self.shared().trust.clone()
    }
    pub(crate) fn root_body_limit(&self) -> i64 {
        self.shared().options.body_limit
    }
    pub(crate) fn request_logging_disabled(&self) -> bool {
        self.shared().options.disable_request_logging
    }
    pub(crate) fn reply_serializer(&self) -> Option<ReplySerializer> {
        self.inherited(|s| s.reply_serializer.borrow().clone())
    }
    /// `this[kErrorHandler]`.
    pub(crate) fn error_handler_chain(&self) -> Rc<ErrorHandler> {
        self.inherited(|s| s.error_handler.borrow().clone()).unwrap_or_else(|| {
            let func: ErrorHandlerFn = Rc::new(|e, _, _| Box::pin(async move { Err(e) }));
            Rc::new(ErrorHandler { func, parent: None })
        })
    }
    /// `this[kFourOhFourContext]`.
    pub(crate) fn not_found_context(&self) -> Option<Rc<Context>> {
        self.inherited(|s| s.not_found.borrow().clone()).map(|slot| slot.borrow().clone())
    }
    /// The root's, for a request no router took.
    pub(crate) fn root_not_found_context(&self) -> Option<Rc<Context>> {
        std::iter::successors(Some(self), |s| s.0.parent.as_ref()).last()?.not_found_context()
    }

    pub(crate) fn throw_if_started(&self, what: &str) -> Result<()> {
        if self.shared().started.get() { Err(fst_err_instance_already_listening(what)) } else { Ok(()) }
    }
    /// An error of a declaration: the first one fails the start.
    fn failed(&self, error: Error) {
        let shared = self.shared();
        if shared.started.get() || shared.boot.booted.get() {
            return rt::tick::uncaught(&error);
        }
        shared.boot.error.borrow_mut().get_or_insert(error);
    }
    fn recorded(&self, result: Result<()>) -> &Self {
        if let Err(e) = result {
            self.failed(e);
        }
        self
    }
    /// `this.after(f)`: once the plugins declared before it loaded.
    pub(crate) fn step(&self, f: impl FnOnce() + 'static) -> Result<()> {
        self.shared().boot.add(self, Kind::Step(Box::new(f))).queued()
    }

    shorthands! {
        /// `app.get(path, handler)`; a HEAD route comes with it.
        get get_with "GET";
        /// `app.post(path, handler)`.
        post post_with "POST";
        /// `app.put(path, handler)`.
        put put_with "PUT";
        /// `app.patch(path, handler)`.
        patch patch_with "PATCH";
        /// `app.delete(path, handler)`.
        delete delete_with "DELETE";
        /// `app.head(path, handler)`.
        head head_with "HEAD";
        /// `app.options(path, handler)`.
        options options_with "OPTIONS";
    }
    /// `app.all(path, handler)`: every method.
    pub fn all<F, R>(&self, path: &str, f: impl Fn(Request, Reply) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Into<Payload> + 'static,
    {
        self.all_with(path, RouteOptions::default(), f)
    }
    /// The same, with options.
    pub fn all_with<F, R>(&self, path: &str, options: RouteOptions, f: impl Fn(Request, Reply) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Into<Payload> + 'static,
    {
        let method = METHODS.map(String::from).into();
        self.route(Route { method, url: path.into(), handler: Some(handler(f)), options, ..Default::default() })
    }
    /// `app.get(path, { websocket: true }, (socket, request) => …)`, in a scope registered after the websocket plugin.
    pub fn get_ws<F>(&self, path: &str, f: impl Fn(WebSocket, Request) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<()>> + 'static,
    {
        self.get_ws_with(path, RouteOptions::default(), f)
    }
    /// The same, with more options.
    pub fn get_ws_with<F>(&self, path: &str, options: RouteOptions, f: impl Fn(WebSocket, Request) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<()>> + 'static,
    {
        let ws_handler = Some(ws_handler(f));
        self.route(Route { method: vec!["GET".into()], url: path.into(), websocket: true, ws_handler, options, ..Default::default() })
    }
    /// `app.route(options)`.
    pub fn route(&self, route: Route) -> &Self {
        self.recorded(self.try_route(route))
    }
    /// `app.route(options)`, answering here what is wrong with it.
    pub fn try_route(&self, route: Route) -> Result<()> {
        self.add_route(route, false)
    }
    /// `app.hasRoute({ method, url })`: whether `url` is a declared pattern (prefix included).
    pub fn has_route(&self, method: &str, url: &str) -> bool {
        self.shared().router.borrow().find_route(&method.to_uppercase(), url).is_some()
    }

    /// Adds a hook here and to the scopes that exist by then.
    fn add_hook(&self, add: impl Fn(&mut Hooks) + 'static) -> &Self {
        fn each(s: &Fastify, add: &dyn Fn(&mut Hooks)) {
            add(&mut s.0.hooks.borrow_mut());
            let children = s.0.children.borrow().clone();
            children.iter().for_each(|c| each(c, add));
        }
        let this = self.clone();
        let done = self.throw_if_started("Cannot call \"addHook\"!").and_then(|()| self.step(move || each(&this, &add)));
        self.recorded(done)
    }
    fn add_own_hook(&self, add: impl FnOnce(&mut Hooks)) -> &Self {
        let done = self.throw_if_started("Cannot call \"addHook\"!").map(|()| add(&mut self.0.hooks.borrow_mut()));
        self.recorded(done)
    }
    hooks! {
        /// `addHook("onRequest", f)`: before anything of the body is read. One that answers ends with the reply's
        /// `send`, any other with `Ok(())`.
        on_request;
        /// `addHook("preValidation", f)`: the body is parsed.
        pre_validation;
        /// `addHook("preHandler", f)`: right before the handler.
        pre_handler;
        /// `addHook("onResponse", f)`: the answer is out.
        on_response;
        /// `addHook("onTimeout", f)`: the connection was silent for `connection_timeout`.
        on_timeout;
    }
    /// `addHook("preParsing", f)`: may put another stream in the body's place.
    pub fn pre_parsing<F, R>(&self, f: impl Fn(Request, Reply, Readable) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Changed<Readable> + 'static,
    {
        let hook: PreParsingHook = Rc::new(move |request, reply, stream| {
            let fut = f(request, reply, stream);
            Box::pin(async move { fut.await.map(Changed::changed) })
        });
        self.add_hook(move |h| h.life.pre_parsing.push(hook.clone()))
    }
    /// `addHook("preSerialization", f)`: an object about to become JSON; `Ok(Some(payload))` replaces it.
    pub fn pre_serialization<F, R>(&self, f: impl Fn(Request, Reply, Payload) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Changed<Payload> + 'static,
    {
        let hook = changing(f);
        self.add_hook(move |h| h.life.pre_serialization.push(hook.clone()))
    }
    /// `addHook("onSend", f)`: the payload as it goes out; `Ok(Some(payload))` replaces it, `Ok(())` keeps it.
    pub fn on_send<F, R>(&self, f: impl Fn(Request, Reply, Payload) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Changed<Payload> + 'static,
    {
        let hook = changing(f);
        self.add_hook(move |h| h.life.on_send.push(hook.clone()))
    }
    /// `addHook("onError", f)`: an error on its way to the error handler. `send` fails in here.
    pub fn on_error<F>(&self, f: impl Fn(Request, Reply, Error) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<()>> + 'static,
    {
        let hook: ErrorHook = Rc::new(move |request, reply, error| Box::pin(f(request, reply, error)));
        self.add_hook(move |h| h.life.on_error.push(hook.clone()))
    }
    /// `addHook("onRequestAbort", f)`: the client left before its whole request was read.
    pub fn on_request_abort<F>(&self, f: impl Fn(Request) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<()>> + 'static,
    {
        let hook: AbortHook = Rc::new(move |request| Box::pin(f(request)));
        self.add_hook(move |h| h.life.on_request_abort.push(hook.clone()))
    }
    /// `addHook("preClose", f)`: `close` was called and connections are still open. Runs once per scope that exists.
    pub fn pre_close<F>(&self, f: impl Fn(Fastify) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<()>> + 'static,
    {
        let hook = app_hook(f);
        self.add_hook(move |h| h.pre_close.push(hook.clone()))
    }
    /// `addHook("onRegister", f)`: a new scope, before its plugin runs.
    pub fn on_register(&self, f: impl Fn(&Fastify, &RegisterOptions) + 'static) -> &Self {
        let hook: RegisterHook = Rc::new(f);
        self.add_hook(move |h| h.on_register.push(hook.clone()))
    }
    /// `addHook("onRoute", f)`: every route declared after this, here and in the scopes made after this.
    pub fn on_route(&self, f: impl Fn(&mut Route) -> Result<()> + 'static) -> &Self {
        self.add_own_hook(|h| h.on_route.push(Rc::new(f)))
    }
    /// `addHook("onReady", f)`: everything loaded, before `ready` resolves.
    pub fn on_ready<F>(&self, f: impl Fn(Fastify) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<()>> + 'static,
    {
        self.add_own_hook(|h| h.on_ready.push(app_hook(f)))
    }
    /// `addHook("onListen", f)`: `listen` succeeded; what it fails with is only logged.
    pub fn on_listen<F>(&self, f: impl Fn(Fastify) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<()>> + 'static,
    {
        self.add_own_hook(|h| h.on_listen.push(app_hook(f)))
    }
    /// `addHook("onClose", f)`: the server closed; the last one added runs first.
    pub fn on_close<F>(&self, f: impl Fn(Fastify) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<()>> + 'static,
    {
        let done = self.throw_if_started("Cannot call \"addHook\"!");
        if done.is_ok() {
            self.shared().on_close.borrow_mut().push((self.clone(), app_hook(f)));
        }
        self.recorded(done)
    }

    /// `app.setErrorHandler(f)`: for this scope's routes declared after it, and the scopes in it. An error it answers with
    /// goes to the handler around it.
    pub fn set_error_handler<F, R>(&self, f: impl Fn(Error, Request, Reply) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Into<Payload> + 'static,
    {
        let done = self.throw_if_started("Cannot call \"setErrorHandler\"!");
        if done.is_ok() {
            let made = ErrorHandler { func: error_handler(f), parent: Some(self.error_handler_chain()) };
            *self.0.error_handler.borrow_mut() = Some(Rc::new(made));
        }
        self.recorded(done)
    }
    /// `app.setNotFoundHandler(f)`: for every path no route takes, under the scope's prefix. Once per prefix.
    pub fn set_not_found_handler<F, R>(&self, f: impl Fn(Request, Reply) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Into<Payload> + 'static,
    {
        self.set_not_found_handler_with(RouteOptions::default(), f)
    }
    /// `app.setNotFoundHandler({ preHandler, … }, f)`: only the hooks and the error handler of the options count.
    pub fn set_not_found_handler_with<F, R>(&self, options: RouteOptions, f: impl Fn(Request, Reply) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Into<Payload> + 'static,
    {
        let done = self.throw_if_started("Cannot call \"setNotFoundHandler\"!").and_then(|()| {
            if self.inherited(|s| s.can_set_not_found.get()) == Some(false) {
                let prefix = if self.prefix().is_empty() { "/" } else { self.prefix() };
                return Err(Error::new(format!("Not found handler already set for Fastify instance with prefix: '{prefix}'")));
            }
            self.inherited(|s| s.own_not_found.then(|| s.can_set_not_found.set(Some(false))));
            self.declare_not_found(options, handler(f))
        });
        self.recorded(done)
    }
    fn declare_not_found(&self, options: RouteOptions, handler: Handler) -> Result<()> {
        *self.shared().bad_url_handler.borrow_mut() = Some(handler.clone());
        let this = self.clone();
        self.step(move || {
            let done = this.add_not_found(options, handler);
            this.recorded(done);
        })
    }
    /// `_setNotFoundHandler`.
    fn add_not_found(&self, options: RouteOptions, handler: Handler) -> Result<()> {
        let shared = self.shared();
        let prefix = if self.prefix().is_empty() { "/" } else { self.prefix() };
        let context = Rc::new(Context {
            server: self.clone(),
            handler,
            method: vec![],
            url: None,
            error_handler: RefCell::new(self.error_handler_chain()),
            parsers: self.parsers(),
            parser_limit: Cell::new(Some(shared.options.body_limit)),
            hooks: RefCell::default(),
            log_level: self.log_level(),
            not_found: RefCell::default(),
            by_fastify: false,
        });
        let this = self.clone();
        shared.boot.on_pre_ready(move || {
            let Some(context) = this.not_found_context() else { return };
            *context.hooks.borrow_mut() = Rc::new(this.hooks().concat(&options.hooks));
            let parent = this.error_handler_chain();
            *context.error_handler.borrow_mut() = match options.error_handler {
                Some(func) => Rc::new(ErrorHandler { func, parent: Some(parent) }),
                None => parent,
            };
        });
        if let (Some(slot), "/") = (self.inherited(|s| s.not_found.borrow().clone()), prefix) {
            *slot.borrow_mut() = context;
            return Ok(());
        }
        let slot: Slot = Rc::new(RefCell::new(context));
        self.inherited(|s| s.own_not_found.then(|| *s.not_found.borrow_mut() = Some(slot.clone())));
        let rest = format!("{prefix}{}", if prefix.ends_with('/') { "*" } else { "/*" });
        let mut router = shared.not_found_router.borrow_mut();
        for path in [rest.as_str(), prefix] {
            for method in HTTP_METHODS {
                router.on(method, path, slot.clone())?;
            }
        }
        Ok(())
    }

    /// `app.addContentTypeParser(type, (request, payload, done) => …)`: the parser gets the request's stream, unread.
    /// `*` is any type without a parser of its own; a type may be a regular expression.
    pub fn add_content_type_parser<F, B>(&self, pattern: impl Into<Pattern>, f: impl Fn(Request, Readable) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<B>> + 'static,
        B: Into<Body> + 'static,
    {
        self.add_content_type_parser_with(pattern, ParserOptions::default(), move |request, body| {
            let stream = if let RawBody::Stream(s) = body { s } else { request.payload_stream() };
            f(request, stream)
        })
    }
    /// `app.addContentTypeParser(type, { parseAs, bodyLimit }, f)`.
    pub fn add_content_type_parser_with<F, B>(&self, pattern: impl Into<Pattern>, options: ParserOptions, f: impl Fn(Request, RawBody) -> F + 'static) -> &Self
    where
        F: Future<Output = Result<B>> + 'static,
        B: Into<Body> + 'static,
    {
        let run: crate::content_type::ParserFn = Rc::new(move |request, body| {
            let fut = f(request, body);
            Box::pin(async move { fut.await.map(Into::into) })
        });
        let limit = options.body_limit.unwrap_or(self.shared().options.body_limit);
        self.edit_parsers("addContentTypeParser", |p| p.add(pattern.into(), options.parse_as, limit, run))
    }
    /// `app.removeContentTypeParser(type)`.
    pub fn remove_content_type_parser(&self, pattern: impl Into<Pattern>) -> &Self {
        self.edit_parsers("removeContentTypeParser", |p| {
            p.remove(&pattern.into());
            Ok(())
        })
    }
    /// `app.removeAllContentTypeParsers()`: JSON and text too.
    pub fn remove_all_content_type_parsers(&self) -> &Self {
        self.edit_parsers("removeAllContentTypeParsers", |p| {
            p.remove_all();
            Ok(())
        })
    }
    fn edit_parsers(&self, what: &str, edit: impl FnOnce(&mut Parsers) -> Result<()>) -> &Self {
        let done = if self.shared().started.get() {
            Err(fst_err_ctp_instance_already_started(what))
        } else {
            edit(&mut self.0.parsers.borrow_mut())
        };
        self.recorded(done)
    }
    /// `app.hasContentTypeParser(type)`.
    pub fn has_content_type_parser(&self, pattern: impl Into<Pattern>) -> bool {
        self.0.parsers.borrow().has(&pattern.into())
    }
    /// `app.setReplySerializer(f)`: instead of `JSON.stringify`, for this scope.
    pub fn set_reply_serializer(&self, f: impl Fn(&Value, i64) -> Result<String> + 'static) -> &Self {
        let done = self.throw_if_started("Cannot call \"setReplySerializer\"!");
        if done.is_ok() {
            *self.0.reply_serializer.borrow_mut() = Some(Rc::new(f));
        }
        self.recorded(done)
    }
    /// `app.decorateRequest(name, null)`: `request.set(name, …)` works without; a second one with the name fails.
    pub fn decorate_request(&self, name: &str) -> &Self {
        let done = if self.shared().started.get() {
            Err(fst_err_dec_after_start(name))
        } else if self.has_request_decorator(name) {
            Err(fst_err_dec_already_present(name))
        } else {
            self.0.decorations.borrow_mut().push(name.into());
            Ok(())
        };
        self.recorded(done)
    }
    /// `app.hasRequestDecorator(name)`.
    pub fn has_request_decorator(&self, name: &str) -> bool {
        self.inherited(|s| s.decorations.borrow().iter().any(|d| d == name).then_some(())).is_some()
    }

    /// `app.register(async (scope) => …)`: hooks, parsers and handlers it adds stay in the scope. Loads with the
    /// app, after what was declared before it; awaited, it loads now.
    pub fn register<F: Future<Output = Result<()>> + 'static>(&self, f: impl FnOnce(Fastify) -> F + 'static) -> Registration {
        self.register_with(RegisterOptions::default(), f)
    }
    /// `app.register(plugin, { prefix, logLevel })`.
    pub fn register_with<F: Future<Output = Result<()>> + 'static>(&self, options: RegisterOptions, f: impl FnOnce(Fastify) -> F + 'static) -> Registration {
        self.shared().boot.add(self, Kind::Scope(plugin(f), options))
    }
    /// `app.register(fp(plugin))`: no scope of its own, what it adds is this one's.
    pub fn register_plugin<F: Future<Output = Result<()>> + 'static>(&self, name: &str, f: impl FnOnce(Fastify) -> F + 'static) -> Registration {
        let options = RegisterOptions { name: Some(name.into()), ..Default::default() };
        self.shared().boot.add(self, Kind::Shared(plugin(f), options))
    }
    /// `app.after(f)`: once what was registered before it loaded, with the error of that, if any: taken, it no longer
    /// fails the start unless `f` answers it.
    pub fn after<F: Future<Output = Result<()>> + 'static>(&self, f: impl FnOnce(Option<Error>) -> F + 'static) -> Registration {
        self.shared().boot.add(self, Kind::After(Box::new(move |e| Box::pin(f(e)))))
    }

    /// `app.ready()`: loads every plugin and runs the `onReady` hooks; once.
    pub fn ready(&self) -> Promise<Result<()>> {
        let shared = self.shared();
        if let Some(p) = &*shared.ready.borrow() {
            return p.clone();
        }
        let done = Deferred::new();
        *shared.ready.borrow_mut() = Some(done.promise());
        let (this, promise) = (self.clone(), done.promise());
        spawn(async move {
            let shared = this.shared();
            shared.boot.start(&this).await;
            let error = shared.boot.error.borrow().clone();
            let result = match error {
                Some(e) => Err(e),
                // Closed before it was ready.
                None if shared.started.get() => Ok(()),
                None => this.root().run_app_hooks("onReady", |h| &h.on_ready).await,
            };
            shared.started.set(true);
            done.resolve(result);
        })
        .detach();
        promise
    }
    fn root(&self) -> Self {
        std::iter::successors(Some(self), |s| s.0.parent.as_ref()).last().unwrap_or(self).clone()
    }
    /// `hookRunnerApplication`: the scope's, then those of the scopes in it. The first error ends it.
    fn run_app_hooks(&self, name: &'static str, of: fn(&Hooks) -> &Vec<AppHook>) -> rt::LocalBoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let hooks = of(&self.0.hooks.borrow()).clone();
            let timeout = self.shared().options.plugin_timeout;
            for hook in hooks {
                let running = spawn(hook(self.clone()));
                let result = match running.peek() {
                    Some(r) => r,
                    None if timeout <= 0 => running.await,
                    None => {
                        let done = Deferred::new();
                        let late = done.clone();
                        let timer = time::set_timeout(timeout, move || {
                            late.resolve(Err(fst_err_hook_timeout(name)));
                        });
                        let settle = done.clone();
                        spawn(async move { settle.resolve(running.await) }).detach();
                        let r = done.promise().await;
                        timer.clear();
                        r
                    }
                };
                result?;
            }
            let children = self.0.children.borrow().clone();
            for c in children {
                c.run_app_hooks(name, of).await?;
            }
            Ok(())
        })
    }

    /// `app.close()`: answers 503 to new requests, runs the `preClose` hooks, waits for the connections to end, then
    /// runs the `onClose` hooks, last added first. The last error of a hook fails it.
    pub fn close(&self) -> Promise<Result<()>> {
        let shared = self.shared();
        if let Some(p) = &*shared.closed.borrow() {
            return p.clone();
        }
        let done = Deferred::new();
        *shared.closed.borrow_mut() = Some(done.promise());
        let (this, promise) = (self.clone(), done.promise());
        spawn(async move {
            let shared = this.shared();
            shared.boot.start(&this).await;
            let starting = shared.ready.borrow().clone();
            if let Some(p) = starting {
                let _ = p.await;
            }
            shared.started.set(true);
            shared.closing.set(true);
            let mut error = this.root().run_app_hooks("preClose", |h| &h.pre_close).await.err();
            if shared.listening.get() {
                shared.server.close_idle_connections();
            }
            // Not running is no error.
            let _ = shared.server.close().await;
            let hooks: Vec<_> = shared.on_close.take();
            for (scope, hook) in hooks.into_iter().rev() {
                if let Err(e) = hook(scope).await {
                    error = Some(e);
                }
            }
            done.resolve(error.map_or(Ok(()), Err));
        })
        .detach();
        promise
    }

    /// `app.listen({ port, host })` or `{ path }`: loads the app, and answers where it listens (`http://127.0.0.1:3000`, or
    /// the path). Without a host it is `localhost`, on each of its addresses.
    pub fn listen(&self, options: impl Into<ListenOptions>) -> Promise<Result<String>> {
        let (this, mut options) = (self.clone(), options.into());
        spawn(async move {
            let shared = this.shared();
            if shared.listening.get() {
                return Err(if shared.closing.get() { fst_err_reopened_close_server() } else { fst_err_reopened_server() });
            }
            this.ready().await?;
            if options.path.is_none() && options.host.is_none() {
                options.host = Some("localhost".into());
            }
            if let Err(e) = shared.server.listen(options.clone()).await {
                shared.listening.set(false);
                return Err(e);
            }
            shared.listening.set(true);
            let address = this.log_address(&shared.server);
            if options.path.is_none() && options.host.as_deref() == Some("localhost") {
                this.listen_secondary(&options).await;
            }
            let app = this.clone();
            rt::next_tick(move || spawn(async move { app.root().run_listen_hooks().await }).detach());
            // The hooks that do not wait have run by the time the caller goes on.
            rt::promise::tick().await;
            Ok(address)
        })
    }
    fn log_address(&self, server: &Server) -> String {
        let address = server.address().as_ref().map(origin).unwrap_or_default();
        self.log().info(&format!("Server listening at {address}"));
        address
    }
    /// `multipleBindings`: the other addresses of `localhost`, on the same port.
    async fn listen_secondary(&self, options: &ListenOptions) {
        let main = self.server();
        let (Some(first), Some(host)) = (main.address_info(), &options.host) else { return };
        let Ok(all) = rt::dns::lookup_all(host).await else { return };
        for other in all.into_iter().filter(|a| a.address != first.address) {
            let server = make_server(&self.shared().options);
            self.serve(&server);
            forward_upgrades(&server, main);
            let at = ListenOptions { host: Some(other.address), port: first.port, ..options.clone() };
            if server.listen(at).await.is_err() {
                continue;
            }
            self.log_address(&server);
            self.shared().secondary.borrow_mut().push(server.clone());
            main.on_close(move || {
                server.close().detach();
                server.close_idle_connections();
            });
        }
    }
    fn run_listen_hooks(&self) -> rt::LocalBoxFuture<'_, ()> {
        Box::pin(async move {
            let hooks = self.0.hooks.borrow().on_listen.clone();
            for hook in hooks {
                if let Err(e) = hook(self.clone()).await {
                    self.log().error_with(&e, None);
                }
            }
            let children = self.0.children.borrow().clone();
            for c in children {
                spawn(async move { c.run_listen_hooks().await }).detach();
            }
        })
    }
    /// Answers a server's requests, upgrades and protocol errors.
    fn serve(&self, server: &Server) {
        let app = self.clone();
        server.on_request(move |req, res| app.routing(req, res));
        let log = self.log().clone();
        server.on_client_error(move |e, socket| client_error(&log, e, socket));
    }
    /// `app.routing(req, res)`: answers a request that came some other way.
    pub fn routing(&self, req: &IncomingMessage, res: &ServerResponse) {
        lifecycle::dispatch(self, req, res, None);
    }
    pub(crate) fn started(&self) -> bool {
        self.shared().started.get()
    }
}

fn app_hook<F: Future<Output = Result<()>> + 'static>(f: impl Fn(Fastify) -> F + 'static) -> AppHook {
    Rc::new(move |app| Box::pin(f(app)))
}
fn changing<F, R>(f: impl Fn(Request, Reply, Payload) -> F + 'static) -> PayloadHook
where
    F: Future<Output = Result<R>> + 'static,
    R: Changed<Payload> + 'static,
{
    Rc::new(move |request, reply, payload| {
        let fut = f(request, reply, payload);
        Box::pin(async move { fut.await.map(Changed::changed) })
    })
}
/// `getServerInstance`.
fn make_server(options: &FastifyOptions) -> Server {
    let server = Server::new(options.http.clone());
    server.set_keep_alive_timeout(options.keep_alive_timeout);
    server.set_request_timeout(options.request_timeout);
    server.set_timeout(options.connection_timeout);
    server
}
/// `http://host:port`, or a socket's bare path.
fn origin(address: &Address) -> String {
    match address {
        Address::Path(p) => p.clone(),
        Address::Tcp(a) if a.address.contains(':') => format!("http://[{}]:{}", a.address, a.port),
        Address::Tcp(a) => format!("http://{}:{}", a.address, a.port),
    }
}
/// `defaultClientErrorHandler`: what could not be read as a request.
fn client_error(log: &Logger, error: &Error, socket: &rt::http::Socket) {
    if error.code() == Some("ECONNRESET") || socket.destroyed() {
        return;
    }
    let (status, message, label) = match error.code() {
        Some("ERR_HTTP_REQUEST_TIMEOUT") => (408, "Client Timeout", "timeout"),
        Some("HPE_HEADER_OVERFLOW") => (431, "Exceeded maximum allowed HTTP header size", "header_overflow"),
        _ => (400, "Client Error", "error"),
    };
    let text = status_text(status).unwrap_or_default();
    let body = format!(r#"{{"error":"{text}","message":"{message}","statusCode":{status}}}"#);
    log.trace_with(Fields::err(error), format!("client {label}").as_str());
    if socket.writable() {
        socket.write(format!("HTTP/1.1 {status} {text}\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}", body.len()));
    }
    socket.destroy_with(error.clone());
}
