//! Handlers and hooks: their boxed types, and how a chain of them runs.
use crate::{Payload, Reply, Request, Route};
use rt::stream::Readable;
use rt::{Error, LocalBoxFuture, Result};
use std::future::Future;
use std::rc::Rc;
use ws::WebSocket;

/// A route's handler. Any `Fn(Request, Reply) -> impl Future<Output = Result<impl Into<Payload>>>` becomes one with
/// [`handler`].
pub type Handler = Rc<dyn Fn(Request, Reply) -> LocalBoxFuture<'static, Result<Payload>>>;
/// An `onRequest`, `preValidation`, `preHandler` or `onResponse` hook.
pub type Hook = Handler;
/// The handler of a WebSocket route: `(socket, request)`.
pub type WsHandler = Rc<dyn Fn(WebSocket, Request) -> LocalBoxFuture<'static, Result<()>>>;
/// `setErrorHandler`'s: `(error, request, reply)`.
pub type ErrorHandlerFn = Rc<dyn Fn(Error, Request, Reply) -> LocalBoxFuture<'static, Result<Payload>>>;
/// `(request, reply, payload)`: `None` keeps the payload.
pub type PayloadHook = Rc<dyn Fn(Request, Reply, Payload) -> LocalBoxFuture<'static, Result<Option<Payload>>>>;
/// `(request, reply, stream)`: the stream the body is read from instead.
pub type PreParsingHook = Rc<dyn Fn(Request, Reply, Readable) -> LocalBoxFuture<'static, Result<Option<Readable>>>>;
/// `(request, reply, error)`.
pub type ErrorHook = Rc<dyn Fn(Request, Reply, Error) -> LocalBoxFuture<'static, Result<()>>>;
/// `(request)`.
pub type AbortHook = Rc<dyn Fn(Request) -> LocalBoxFuture<'static, Result<()>>>;
/// An `onReady`, `onListen`, `preClose` or `onClose` hook.
pub type AppHook = Rc<dyn Fn(crate::Fastify) -> LocalBoxFuture<'static, Result<()>>>;
/// `onRoute`: may change the route before it is added.
pub type RouteHook = Rc<dyn Fn(&mut Route) -> Result<()>>;

/// Boxes a handler, or a hook with the same arguments.
pub fn handler<F, R>(f: impl Fn(Request, Reply) -> F + 'static) -> Handler
where
    F: Future<Output = Result<R>> + 'static,
    R: Into<Payload> + 'static,
{
    Rc::new(move |request, reply| {
        let fut = f(request, reply);
        Box::pin(async move { fut.await.map(Into::into) })
    })
}
/// Boxes a WebSocket route's handler.
pub fn ws_handler<F>(f: impl Fn(WebSocket, Request) -> F + 'static) -> WsHandler
where
    F: Future<Output = Result<()>> + 'static,
{
    Rc::new(move |socket, request| Box::pin(f(socket, request)))
}
/// Boxes an error handler.
pub fn error_handler<F, R>(f: impl Fn(Error, Request, Reply) -> F + 'static) -> ErrorHandlerFn
where
    F: Future<Output = Result<R>> + 'static,
    R: Into<Payload> + 'static,
{
    Rc::new(move |error, request, reply| {
        let fut = f(error, request, reply);
        Box::pin(async move { fut.await.map(Into::into) })
    })
}
pub(crate) fn payload_hook<F>(f: impl Fn(Request, Reply, Payload) -> F + 'static) -> PayloadHook
where
    F: Future<Output = Result<Option<Payload>>> + 'static,
{
    Rc::new(move |request, reply, payload| Box::pin(f(request, reply, payload)))
}

/// `setErrorHandler`'s chain: an error thrown by one goes to its parent.
pub(crate) struct ErrorHandler {
    pub func: ErrorHandlerFn,
    pub parent: Option<Rc<ErrorHandler>>,
}

/// The hooks of a request's life, in the order they run. For a route's own, see [`crate::RouteOptions`].
#[derive(Clone, Default)]
pub struct LifecycleHooks {
    pub on_request: Vec<Hook>,
    pub pre_parsing: Vec<PreParsingHook>,
    pub pre_validation: Vec<Hook>,
    pub pre_handler: Vec<Hook>,
    /// Before an object is serialised.
    pub pre_serialization: Vec<PayloadHook>,
    pub on_error: Vec<ErrorHook>,
    /// Before anything is sent; may change the payload.
    pub on_send: Vec<PayloadHook>,
    /// After everything was sent.
    pub on_response: Vec<Hook>,
    /// When the client left before its answer.
    pub on_request_abort: Vec<AbortHook>,
    /// When the connection's timeout fired.
    pub on_timeout: Vec<Hook>,
}
impl LifecycleHooks {
    /// `this[kHooks][hook].concat(route[hook])`.
    pub(crate) fn concat(&self, more: &LifecycleHooks) -> Self {
        let mut all = self.clone();
        all.on_request.extend(more.on_request.iter().cloned());
        all.pre_parsing.extend(more.pre_parsing.iter().cloned());
        all.pre_validation.extend(more.pre_validation.iter().cloned());
        all.pre_handler.extend(more.pre_handler.iter().cloned());
        all.pre_serialization.extend(more.pre_serialization.iter().cloned());
        all.on_error.extend(more.on_error.iter().cloned());
        all.on_send.extend(more.on_send.iter().cloned());
        all.on_response.extend(more.on_response.iter().cloned());
        all.on_request_abort.extend(more.on_request_abort.iter().cloned());
        all.on_timeout.extend(more.on_timeout.iter().cloned());
        all
    }
}

/// How a chain of hooks ended.
pub(crate) enum Flow {
    Continue,
    /// One of them answered.
    Stop,
    Failed(Error),
}
/// `hookRunnerGenerator(hookIterator)`: stops once the reply was sent.
pub(crate) async fn run_hooks(hooks: &[Hook], request: &Request, reply: &Reply) -> Flow {
    for hook in hooks {
        if reply.sent() {
            return Flow::Stop;
        }
        match hook(request.clone(), reply.clone()).await {
            Err(e) => return Flow::Failed(e),
            // `return reply` waits for the answer; so does one given without returning it.
            Ok(Payload::Reply) => reply.settled().await,
            Ok(_) if reply.is_sending() => reply.settled().await,
            Ok(_) => {}
        }
    }
    if reply.sent() { Flow::Stop } else { Flow::Continue }
}
/// `onSendHookRunner`: the payload after every hook, or the error of one.
pub(crate) async fn run_payload_hooks(hooks: &[PayloadHook], request: &Request, reply: &Reply, payload: Payload) -> Result<Payload> {
    let mut payload = payload;
    for hook in hooks {
        if let Some(p) = hook(request.clone(), reply.clone(), payload.clone()).await? {
            payload = p;
        }
    }
    Ok(payload)
}
