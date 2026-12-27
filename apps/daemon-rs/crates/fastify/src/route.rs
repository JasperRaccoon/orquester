//! What a route is declared with, and how it reaches the router (`lib/route.js`, `lib/headRoute.js`).
use crate::context::Context;
use crate::errors::*;
use crate::hooks::{ErrorHandler, ErrorHandlerFn, Handler, LifecycleHooks, WsHandler, handler, payload_hook};
use crate::logger::Fields;
use crate::{Fastify, Level, Payload, Reply, Request};
use rt::Result;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `supportedMethods`: what `all` declares, and what a route may be for.
pub(crate) const METHODS: [&str; 18] = [
    "DELETE", "GET", "HEAD", "PATCH", "POST", "PUT", "OPTIONS", "PROPFIND", "PROPPATCH", "MKCOL", "COPY", "MOVE", "LOCK", "UNLOCK", "TRACE",
    "SEARCH", "REPORT", "MKCALENDAR",
];

/// Which paths `/` in a scope with a prefix answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrefixTrailingSlash {
    /// `/prefix` and `/prefix/`.
    #[default]
    Both,
    /// `/prefix/`.
    Slash,
    /// `/prefix`.
    NoSlash,
}

/// The second argument of `app.get(path, options, handler)`: `RouteOptions { body_limit: Some(n), ..Default::default() }`.
#[derive(Clone, Default)]
pub struct RouteOptions {
    /// Bytes a JSON, text or buffer body may have; the app's when `None`. Stream parsers have no limit.
    pub body_limit: Option<i64>,
    pub log_level: Option<Level>,
    /// Asked before the scope's own error handler ([`crate::error_handler`]).
    pub error_handler: Option<ErrorHandlerFn>,
    /// The route's own hooks; they run after the scope's ([`crate::handler`] boxes one).
    pub hooks: LifecycleHooks,
    /// `exposeHeadRoute: false`: a GET without the HEAD that fastify adds.
    pub no_head_route: bool,
    pub prefix_trailing_slash: PrefixTrailingSlash,
}
impl RouteOptions {
    /// `{ bodyLimit }`.
    pub fn body_limit(bytes: i64) -> Self {
        Self { body_limit: Some(bytes), ..Default::default() }
    }
    /// `{ …, onRequest: f }`, after those it has.
    pub fn on_request<F, R>(mut self, f: impl Fn(Request, Reply) -> F + 'static) -> Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Into<Payload> + 'static,
    {
        self.hooks.on_request.push(handler(f));
        self
    }
    /// `{ …, preHandler: f }`, after those it has.
    pub fn pre_handler<F, R>(mut self, f: impl Fn(Request, Reply) -> F + 'static) -> Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Into<Payload> + 'static,
    {
        self.hooks.pre_handler.push(handler(f));
        self
    }
    /// `{ …, errorHandler: f }`.
    pub fn error_handler<F, R>(mut self, f: impl Fn(rt::Error, Request, Reply) -> F + 'static) -> Self
    where
        F: Future<Output = Result<R>> + 'static,
        R: Into<Payload> + 'static,
    {
        self.error_handler = Some(crate::error_handler(f));
        self
    }
}

/// `app.route({ method, url, handler, … })`, and what an `onRoute` hook is given to change.
#[derive(Clone, Default)]
pub struct Route {
    /// `GET`, …: any case.
    pub method: Vec<String>,
    /// The path; with the scope's prefix by the time an `onRoute` hook sees it.
    pub url: String,
    /// The path without the prefix (`routePath`); set by fastify.
    pub route_path: String,
    /// The scope's prefix; set by fastify.
    pub prefix: String,
    pub handler: Option<Handler>,
    /// `{ websocket: true }`: `handler` is what the plugin puts in its place.
    pub websocket: bool,
    /// A WebSocket route's handler (`wsHandler`), next to a `handler` for plain requests if there is one.
    pub ws_handler: Option<WsHandler>,
    pub options: RouteOptions,
}

/// What `Buffer.byteLength` throws for a value sent with a content type that is not JSON.
fn not_bytes(payload: &Payload) -> rt::Error {
    let received = match payload.to_value().unwrap_or_default() {
        Value::Array(_) => "an instance of Array".to_string(),
        Value::Object(_) => "an instance of Object".into(),
        v => format!("type {} ({v})", rt::json::type_of(&v)),
    };
    let text = format!("The \"string\" argument must be of type string or an instance of Buffer or ArrayBuffer. Received {received}");
    rt::Error::node("TypeError", "ERR_INVALID_ARG_TYPE", text)
}
/// `headRouteOnSendHandler`: the length of what a GET would answer, and no body.
async fn head_on_send(reply: Reply, payload: Payload) -> Result<Option<Payload>> {
    if let Payload::Stream(s) = &payload {
        let log = reply.log().clone();
        s.on_error(move |e| log.error_with(Fields::err(e), "Error on Stream found for HEAD route"));
        s.resume();
        return Ok(Some(Payload::Null));
    }
    let size = match &payload {
        Payload::Undefined => 0,
        // `Buffer.byteLength(null)`.
        Payload::Null => return Err(rt::Error::type_error("Cannot read properties of null (reading 'resume')")),
        p @ (Payload::Json(_) | Payload::Serialized(_)) => return Err(not_bytes(p)),
        p => p.bytes().map_or(0, |b| b.len()),
    };
    reply.header("content-length", size.to_string());
    Ok(Some(Payload::Null))
}

impl Fastify {
    /// `router.route.call(this, { options, isFastify })`.
    pub(crate) fn add_route(&self, mut route: Route, by_fastify: bool) -> Result<()> {
        self.throw_if_started("Cannot add route!")?;
        // The HEAD route is declared with what was given here, not with what the `onRoute` hooks made of it.
        let given = route.clone();
        for m in &mut route.method {
            *m = m.to_uppercase();
            if !METHODS.contains(&m.as_str()) {
                return Err(fst_err_route_method_not_supported(m));
            }
        }
        if route.handler.is_none() && route.ws_handler.is_none() {
            return Err(fst_err_route_missing_handler(route.method.join(","), &route.url));
        }
        if let Some(limit) = route.options.body_limit.filter(|l| *l <= 0) {
            return Err(fst_err_route_body_limit_option_not_int(limit));
        }
        let (path, prefix) = (std::mem::take(&mut route.url), self.prefix().to_string());
        let mut add = |path: &str, again: bool| self.add_path(&mut route, &given, &prefix, path, again, by_fastify);
        if path == "/" && !prefix.is_empty() && given.method.iter().any(|m| !m.eq_ignore_ascii_case("HEAD")) {
            let o = &self.shared().options;
            return match given.options.prefix_trailing_slash {
                PrefixTrailingSlash::Slash => add("/", false),
                PrefixTrailingSlash::NoSlash => add("", false),
                PrefixTrailingSlash::Both => {
                    add("", false)?;
                    if o.ignore_trailing_slash || o.ignore_duplicate_slashes && prefix.ends_with('/') { Ok(()) } else { add("/", true) }
                }
            };
        }
        // `/prefix/` and `/route` make `/prefix/route`.
        let path = path.strip_prefix('/').filter(|_| prefix.ends_with('/')).unwrap_or(&path);
        add(path, false)
    }

    /// `addNewRoute`; `again` is the second path of a scope's `/`, which the `onRoute` hooks do not see.
    fn add_path(&self, route: &mut Route, given: &Route, prefix: &str, path: &str, again: bool, by_fastify: bool) -> Result<()> {
        let shared = self.shared();
        route.url = format!("{prefix}{path}");
        route.route_path = path.into();
        route.prefix = prefix.into();
        route.options.log_level = route.options.log_level.or(self.log_level());
        if !again {
            for hook in self.route_hooks() {
                hook(route)?;
            }
        }
        let has = |m: &str| route.method.iter().any(|x| x == m);
        let Some(handler) = route.handler.clone() else {
            return Err(fst_err_route_missing_handler(route.method.join(","), &route.url));
        };
        let context = Rc::new(Context {
            server: self.clone(),
            handler,
            method: route.method.clone(),
            url: Some(route.url.clone()),
            error_handler: RefCell::new(self.error_handler_chain()),
            parsers: self.parsers(),
            parser_limit: Cell::new(route.options.body_limit),
            hooks: RefCell::default(),
            log_level: route.options.log_level,
            not_found: RefCell::default(),
            by_fastify,
        });
        let old_head = shared.router.borrow().find_route("HEAD", &route.url).cloned();
        if has("HEAD") && !by_fastify && old_head.as_ref().is_some_and(|c| c.by_fastify) {
            shared.router.borrow_mut().off("HEAD", &route.url)?;
        }
        for m in &route.method {
            let added = shared.router.borrow_mut().on(m, &route.url, context.clone());
            match added {
                // The HEAD someone declared stays.
                Err(_) if by_fastify => break,
                Err(e) if route.method.len() == 1 && e.message().contains(&format!("Method '{m}' already declared for route")) => {
                    return Err(fst_err_duplicated_route(m, &route.url));
                }
                r => r?,
            }
        }
        let (this, own, hooks) = (self.clone(), route.options.error_handler.clone(), route.options.hooks.clone());
        self.step(move || {
            let parent = this.error_handler_chain();
            *context.error_handler.borrow_mut() = match own {
                Some(func) => Rc::new(ErrorHandler { func, parent: Some(parent) }),
                None => parent,
            };
            let shared = this.0.app.clone();
            shared.boot.on_pre_ready(move || {
                *context.hooks.borrow_mut() = Rc::new(this.hooks().concat(&hooks));
                if let Some(not_found) = this.not_found_context() {
                    let copy = not_found.copy();
                    let mut hooks = (*copy.hooks()).clone();
                    hooks.on_send = context.hooks().on_send.clone();
                    *copy.hooks.borrow_mut() = Rc::new(hooks);
                    *context.not_found.borrow_mut() = Some(Rc::new(copy));
                }
            });
        })?;
        let given_has = |m: &str| given.method.iter().any(|x| x.eq_ignore_ascii_case(m));
        if !given.options.no_head_route && given_has("GET") && !given_has("HEAD") && old_head.is_none() {
            let mut head = Route { method: vec!["HEAD".into()], url: path.into(), ..given.clone() };
            head.options.hooks.on_send.push(payload_hook(|_, reply, payload| head_on_send(reply, payload)));
            self.add_route(head, true)?;
        }
        Ok(())
    }
}
