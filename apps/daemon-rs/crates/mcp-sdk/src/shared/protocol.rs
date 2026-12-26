//! Port of `@modelcontextprotocol/sdk/shared/protocol.js`: requests, responses, notifications, progress, cancellation and
//! timeouts over a [`Transport`], for [`Server`](crate::server::Server) and [`Client`](crate::client::Client) alike.
//!
//! Without a task store: a message that belongs to a task is refused as the SDK refuses it when none is configured.
use crate::shared::transport::{MessageExtraInfo, OnResumptionToken, RequestInfo, Transport, TransportSendOptions};
use crate::types::*;
use crate::zod4::Schema;
use indexmap::IndexMap;
use rt::abort::{AbortController, AbortSignal};
use rt::json::{self, Map, Value, stringify};
use rt::promise::after_microtasks;
use rt::time::{Timer, now_ms, set_timeout};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, spawn};
use serde::Serialize;
use serde_json::json;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::{Rc, Weak};

pub const DEFAULT_REQUEST_TIMEOUT_MSEC: i64 = 60000;

/// Options of `new Server`, `new McpServer` and `new Client` that concern both sides.
#[derive(Clone, Debug, Default)]
pub struct ProtocolOptions {
    /// Requests the other side has no capability for fail before they are sent.
    pub enforce_strict_capabilities: bool,
    /// Notifications by these methods, without params, are sent once for all those of the same turn.
    pub debounced_notification_methods: Vec<String>,
}

/// Options of a request.
#[derive(Clone, Default)]
pub struct RequestOptions {
    /// Told how far it is; asks the other side to say so.
    pub onprogress: Option<Rc<dyn Fn(Progress)>>,
    /// Aborted, the other side is told and the request fails with the reason.
    pub signal: Option<AbortSignal>,
    /// In ms; 60000 by default. Past it the request fails with `ErrorCode::RequestTimeout`.
    pub timeout: Option<i64>,
    /// Each word of progress starts the timeout anew.
    pub reset_timeout_on_progress: bool,
    /// In ms, whatever progress there is.
    pub max_total_timeout: Option<i64>,
    pub related_request_id: Option<RequestId>,
    pub resumption_token: Option<String>,
    pub onresumptiontoken: Option<OnResumptionToken>,
    /// `{ ttl }`: runs it as a task.
    pub task: Option<Value>,
    /// `{ taskId }`: the task it belongs to.
    pub related_task: Option<Value>,
}
/// Options of a notification.
#[derive(Clone, Debug, Default)]
pub struct NotificationOptions {
    pub related_request_id: Option<RequestId>,
    /// `{ taskId }`: the task it belongs to.
    pub related_task: Option<Value>,
}

/// What a request handler gets besides the request.
#[derive(Clone)]
pub struct RequestHandlerExtra {
    /// Aborted when the other side cancels the request or goes away.
    pub signal: AbortSignal,
    pub session_id: Option<String>,
    /// `request.params._meta`.
    pub _meta: Option<Meta>,
    pub auth_info: Option<Value>,
    pub request_id: RequestId,
    pub request_info: Option<RequestInfo>,
    pub task_id: Option<String>,
    pub task_requested_ttl: Option<Value>,
    pub close_sse_stream: Option<Rc<dyn Fn()>>,
    pub close_standalone_sse_stream: Option<Rc<dyn Fn()>>,
    /// None in one made by [`RequestHandlerExtra::new`].
    protocol: Option<Weak<Protocol>>,
}
impl RequestHandlerExtra {
    /// One made by hand, to call a handler without a transport: it has nowhere to send anything.
    pub fn new(request_id: impl Into<RequestId>, signal: AbortSignal) -> Self {
        Self {
            signal,
            session_id: None,
            _meta: None,
            auth_info: None,
            request_id: request_id.into(),
            request_info: None,
            task_id: None,
            task_requested_ttl: None,
            close_sse_stream: None,
            close_standalone_sse_stream: None,
            protocol: None,
        }
    }
    fn protocol(&self) -> Result<Rc<Protocol>> {
        self.protocol.as_ref().and_then(Weak::upgrade).ok_or_else(|| Error::new("Not connected"))
    }
    fn related_task(&self) -> Option<Value> {
        self.task_id.as_ref().filter(|id| !id.is_empty()).map(|id| json!({ "taskId": id }))
    }
    /// `extra.sendNotification`: on the stream of this request; nothing once it is cancelled.
    pub async fn send_notification(&self, notification: Notification) -> Result<()> {
        if self.signal.aborted() {
            return Ok(());
        }
        let options = NotificationOptions { related_request_id: Some(self.request_id.clone()), related_task: self.related_task() };
        self.protocol()?.notification_with(notification, options).await
    }
    /// `extra.sendRequest`: on the stream of this request.
    pub async fn send_request<S: SchemaOf>(&self, request: Request, result_schema: S, options: RequestOptions) -> Result<S::Type> {
        if self.signal.aborted() {
            return Err(McpError::new(ErrorCode::ConnectionClosed, "Request was cancelled").into());
        }
        let options = RequestOptions {
            related_request_id: Some(self.request_id.clone()),
            related_task: options.related_task.or_else(|| self.related_task()),
            ..options
        };
        self.protocol()?.request(request, result_schema, options).await
    }
}

/// What a server or a client checks before it asks or answers.
pub(crate) trait Capabilities {
    fn assert_capability_for_method(&self, method: &str) -> Result<()>;
    fn assert_notification_capability(&self, method: &str) -> Result<()>;
    fn assert_request_handler_capability(&self, method: &str) -> Result<()>;
    fn assert_task_capability(&self, method: &str) -> Result<()>;
    fn assert_task_handler_capability(&self, method: &str) -> Result<()>;
}

pub(crate) type RequestHandler = Rc<dyn Fn(Value, RequestHandlerExtra) -> LocalBoxFuture<'static, Result<Value>>>;
type NotificationHandler = Rc<dyn Fn(Value) -> LocalBoxFuture<'static, Result<()>>>;
type Respond = Rc<dyn Fn(Result<&Value, Error>)>;

struct Timeout {
    timer: Timer,
    start_time: i64,
    timeout: i64,
    max_total_timeout: Option<i64>,
    reset_on_progress: bool,
    on_timeout: Rc<dyn Fn()>,
}

/// One side of a connection. Nobody makes one: `Server` and `Client` are it.
pub struct Protocol {
    this: Weak<Self>,
    options: ProtocolOptions,
    capabilities: Rc<dyn Capabilities>,
    transport: RefCell<Option<Rc<dyn Transport>>>,
    next_id: Cell<i64>,
    request_handlers: RefCell<HashMap<String, RequestHandler>>,
    aborts: RefCell<IndexMap<RequestId, Rc<AbortController>>>,
    notification_handlers: RefCell<HashMap<String, NotificationHandler>>,
    response_handlers: RefCell<IndexMap<i64, Respond>>,
    progress_handlers: RefCell<HashMap<i64, Rc<dyn Fn(Progress)>>>,
    timeouts: RefCell<HashMap<i64, Timeout>>,
    debounced: RefCell<HashSet<String>>,
    onclose: RefCell<Option<Rc<dyn Fn()>>>,
    onerror: RefCell<Option<Rc<dyn Fn(Error)>>>,
    fallback_request: RefCell<Option<RequestHandler>>,
    fallback_notification: RefCell<Option<NotificationHandler>>,
}
impl Protocol {
    pub(crate) fn new(capabilities: Rc<dyn Capabilities>, options: ProtocolOptions) -> Rc<Self> {
        let protocol = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            options,
            capabilities,
            transport: RefCell::default(),
            next_id: Cell::new(0),
            request_handlers: RefCell::default(),
            aborts: RefCell::default(),
            notification_handlers: RefCell::default(),
            response_handlers: RefCell::default(),
            progress_handlers: RefCell::default(),
            timeouts: RefCell::default(),
            debounced: RefCell::default(),
            onclose: RefCell::default(),
            onerror: RefCell::default(),
            fallback_request: RefCell::default(),
            fallback_notification: RefCell::default(),
        });
        let this = protocol.this.clone();
        protocol.set_notification_handler(CancelledNotificationSchema, move |n| {
            if let Some(p) = this.upgrade() {
                p.on_cancel(&n.params);
            }
            async { Ok(()) }
        });
        let this = protocol.this.clone();
        // As it came, to be quoted.
        protocol.set_notification_handler(*ProgressNotificationSchema, move |n| {
            if let Some(p) = this.upgrade() {
                p.on_progress(&n);
            }
            async { Ok(()) }
        });
        protocol.insert_request_handler("ping", Rc::new(|request, _| {
            Box::pin(async move {
                PingRequestSchema.safe_parse(&request)?;
                Ok(json!({}))
            })
        }));
        protocol
    }

    /// `protocol.onclose = f`: the connection is over, whoever ended it.
    pub fn set_onclose(&self, f: impl Fn() + 'static) {
        *self.onclose.borrow_mut() = Some(Rc::new(f));
    }
    /// `protocol.onerror = f`: errors nothing waits for; none of them ends the connection.
    pub fn set_onerror(&self, f: impl Fn(Error) + 'static) {
        *self.onerror.borrow_mut() = Some(Rc::new(f));
    }
    /// `protocol.fallbackRequestHandler = f`: requests with no handler of their own.
    pub fn set_fallback_request_handler<F: Future<Output = Result<Value>> + 'static>(&self, f: impl Fn(Value, RequestHandlerExtra) -> F + 'static) {
        *self.fallback_request.borrow_mut() = Some(Rc::new(move |r, extra| Box::pin(f(r, extra))));
    }
    /// `protocol.fallbackNotificationHandler = f`.
    pub fn set_fallback_notification_handler<F: Future<Output = Result<()>> + 'static>(&self, f: impl Fn(Value) -> F + 'static) {
        *self.fallback_notification.borrow_mut() = Some(Rc::new(move |n| Box::pin(f(n))));
    }
    /// `protocol.transport`: what it is connected to.
    pub fn transport(&self) -> Option<Rc<dyn Transport>> {
        self.transport.borrow().clone()
    }
    fn error(&self, error: Error) {
        let f = self.onerror.borrow().clone();
        if let Some(f) = f {
            f(error);
        }
    }

    /// Takes a transport for its own and starts it. Callbacks it already had are called before the protocol's.
    pub async fn connect(&self, transport: Rc<dyn Transport>) -> Result<()> {
        self.connect_for(transport, Rc::new(())).await
    }
    /// `owner` is what the original's closures are of: it lives as long as the transport does.
    pub(crate) async fn connect_for(&self, transport: Rc<dyn Transport>, owner: Rc<dyn Any>) -> Result<()> {
        if self.transport.borrow().is_some() {
            return Err(Error::new(
                "Already connected to a transport. Call close() before connecting to a new transport, or use a separate Protocol instance per connection.",
            ));
        }
        *self.transport.borrow_mut() = Some(transport.clone());
        let Some(this) = self.this.upgrade() else { return Ok(()) };
        let callbacks = transport.callbacks();
        let before = callbacks.replace_onclose(None);
        let p = this.clone();
        callbacks.set_onclose(move || {
            let _ = &owner;
            if let Some(f) = &before {
                f();
            }
            p.on_close();
        });
        let before = callbacks.replace_onerror(None);
        let p = this.clone();
        callbacks.set_onerror(move |error| {
            if let Some(f) = &before {
                f(error.clone());
            }
            p.error(error);
        });
        let before = callbacks.replace_onmessage(None);
        callbacks.set_onmessage(move |message, extra| {
            if let Some(f) = &before {
                f(message.clone(), extra.clone());
            }
            if is_jsonrpc_result_response(&message) || is_jsonrpc_error_response(&message) {
                this.on_response(&message);
            } else if is_jsonrpc_request(&message) {
                this.on_request(message, extra);
            } else if is_jsonrpc_notification(&message) {
                this.on_notification(message);
            } else {
                this.error(Error::new(format!("Unknown message type: {}", stringify(&message))));
            }
        });
        transport.start().await
    }
    /// Closes the transport; every request still waiting fails with `Connection closed`.
    pub async fn close(&self) -> Result<()> {
        match self.transport() {
            Some(t) => t.close().await,
            None => Ok(()),
        }
    }
    fn on_close(&self) {
        let waiting = self.response_handlers.take();
        self.progress_handlers.borrow_mut().clear();
        self.debounced.borrow_mut().clear();
        self.timeouts.take().values().for_each(|t| t.timer.clear());
        // They stop sending.
        let aborts = self.aborts.borrow().values().cloned().collect::<Vec<_>>();
        aborts.iter().for_each(|a| a.abort());
        self.aborts.borrow_mut().clear();
        let error: Error = McpError::new(ErrorCode::ConnectionClosed, "Connection closed").into();
        *self.transport.borrow_mut() = None;
        let f = self.onclose.borrow().clone();
        if let Some(f) = f {
            f();
        }
        for respond in waiting.values() {
            respond(Err(error.clone()));
        }
    }

    fn on_notification(&self, notification: Value) {
        let own = self.notification_handlers.borrow().get(notification["method"].as_str().unwrap_or_default()).cloned();
        let Some(handler) = own.or_else(|| self.fallback_notification.borrow().clone()) else { return };
        let this = self.this.clone();
        spawn(async move {
            after_microtasks(1).await;
            if let (Err(e), Some(p)) = (handler(notification).await, this.upgrade()) {
                p.error(Error::new(format!("Uncaught error in notification handler: {e}")));
            }
        })
        .detach();
    }
    fn on_cancel(&self, params: &CancelledNotificationParams) {
        // 0 and "" are no ids here.
        let Some(id) = params.request_id.as_ref().filter(|id| **id != 0.into() && **id != "".into()) else { return };
        let abort = self.aborts.borrow().get(id).cloned();
        match (abort, &params.reason) {
            (Some(a), Some(reason)) => a.abort_with(Error::named("", reason.clone())),
            (Some(a), None) => a.abort(),
            _ => {}
        }
    }

    fn on_request(&self, request: Value, extra: MessageExtraInfo) {
        let Some(id) = RequestId::of(&request) else { return };
        let method = request["method"].as_str().unwrap_or_default().to_string();
        let own = self.request_handlers.borrow().get(&method).cloned();
        // The answer goes where the request came from, whatever is connected by then.
        let transport = self.transport();
        let this = self.this.clone();
        let Some(handler) = own.or_else(|| self.fallback_request.borrow().clone()) else {
            let error = json!({ "code": ErrorCode::MethodNotFound, "message": "Method not found" });
            let message = json!({ "jsonrpc": "2.0", "id": id, "error": error });
            if let Some(t) = transport {
                spawn(async move {
                    if let (Err(e), Some(p)) = (t.send(message, TransportSendOptions::default()).await, this.upgrade()) {
                        p.error(Error::new(format!("Failed to send an error response: {e}")));
                    }
                })
                .detach();
            }
            return;
        };
        let abort = Rc::new(AbortController::new());
        self.aborts.borrow_mut().insert(id.clone(), abort.clone());
        let meta = json::get_object(&request, &["params", "_meta"]).cloned();
        let task = request.get("params").filter(|p| is_task_augmented_request_params(p)).and_then(|p| p.get("task")).cloned();
        let extra = RequestHandlerExtra {
            signal: abort.signal(),
            session_id: transport.as_ref().and_then(|t| t.session_id()),
            task_id: json::get_str(&request, &["params", "_meta", RELATED_TASK_META_KEY, "taskId"]).map(str::to_string),
            _meta: meta,
            auth_info: extra.auth_info,
            request_id: id.clone(),
            request_info: extra.request_info,
            task_requested_ttl: task.as_ref().and_then(|t| t.get("ttl")).cloned(),
            close_sse_stream: extra.close_sse_stream,
            close_standalone_sse_stream: extra.close_standalone_sse_stream,
            protocol: Some(this.clone()),
        };
        let capabilities = self.capabilities.clone();
        spawn(async move {
            after_microtasks(1).await;
            let result = async {
                if task.is_some() {
                    capabilities.assert_task_handler_capability(&method)?;
                }
                after_microtasks(1).await;
                handler(request, extra).await
            }
            .await;
            if !abort.signal().aborted() {
                let message = match result {
                    Ok(result) => json!({ "result": result, "jsonrpc": "2.0", "id": id }),
                    Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": error_object(&e) }),
                };
                let sent = match transport {
                    Some(t) => t.send(message, TransportSendOptions::default()).await,
                    None => Ok(()),
                };
                if let (Err(e), Some(p)) = (sent, this.upgrade()) {
                    p.error(Error::new(format!("Failed to send response: {e}")));
                }
            }
            if let Some(p) = this.upgrade() {
                // Another connection may have used the id again since.
                let mut aborts = p.aborts.borrow_mut();
                if aborts.get(&id).is_some_and(|a| Rc::ptr_eq(a, &abort)) {
                    aborts.shift_remove(&id);
                }
            }
        })
        .detach();
    }

    fn on_progress(&self, notification: &Value) {
        let id = json::get(notification, &["params", "progressToken"]).and_then(|t| json::from_ref::<RequestId>(t).ok()).and_then(|t| t.as_number());
        let handler = id.and_then(|id| self.progress_handlers.borrow().get(&id).cloned());
        let (Some(id), Some(handler)) = (id, handler) else {
            let text = stringify(notification);
            return self.error(Error::new(format!("Received a progress notification for an unknown token: {text}")));
        };
        let respond = self.response_handlers.borrow().get(&id).cloned();
        let resets = self.timeouts.borrow().get(&id).is_some_and(|t| t.reset_on_progress);
        if let (Some(respond), true) = (respond, resets)
            && let Err(e) = self.reset_timeout(id)
        {
            self.response_handlers.borrow_mut().shift_remove(&id);
            self.progress_handlers.borrow_mut().remove(&id);
            self.clear_timeout(id);
            return respond(Err(e));
        }
        if let Ok(progress) = json::from_ref(&notification["params"]) {
            handler(progress);
        }
    }
    fn on_response(&self, response: &Value) {
        let id = RequestId::of(response).and_then(|id| id.as_number());
        let respond = id.and_then(|id| self.response_handlers.borrow_mut().shift_remove(&id));
        let (Some(id), Some(respond)) = (id, respond) else {
            return self.error(Error::new(format!("Received a response for an unknown message ID: {}", stringify(response))));
        };
        self.clear_timeout(id);
        // A task goes on telling how far it is after its first answer.
        if json::get_str(response, &["result", "task", "taskId"]).is_none() {
            self.progress_handlers.borrow_mut().remove(&id);
        }
        match response.get("result") {
            Some(result) => respond(Ok(result)),
            None => respond(Err(McpError::of_response(response).into())),
        }
    }

    fn setup_timeout(&self, id: i64, options: &RequestOptions, on_timeout: Rc<dyn Fn()>) {
        let timeout = options.timeout.unwrap_or(DEFAULT_REQUEST_TIMEOUT_MSEC);
        let f = on_timeout.clone();
        let entry = Timeout {
            timer: set_timeout(timeout, move || f()),
            start_time: now_ms(),
            timeout,
            max_total_timeout: options.max_total_timeout.filter(|m| *m != 0),
            reset_on_progress: options.reset_timeout_on_progress,
            on_timeout,
        };
        self.timeouts.borrow_mut().insert(id, entry);
    }
    fn reset_timeout(&self, id: i64) -> Result<()> {
        let mut all = self.timeouts.borrow_mut();
        let Some(info) = all.get_mut(&id) else { return Ok(()) };
        let total = now_ms() - info.start_time;
        if let Some(max) = info.max_total_timeout.filter(|m| total >= *m) {
            all.remove(&id);
            let data = json!({ "maxTotalTimeout": max, "totalElapsed": total });
            return Err(McpError::new(ErrorCode::RequestTimeout, "Maximum total timeout exceeded").with_data(data).into());
        }
        info.timer.clear();
        let f = info.on_timeout.clone();
        info.timer = set_timeout(info.timeout, move || f());
        Ok(())
    }
    fn clear_timeout(&self, id: i64) {
        if let Some(info) = self.timeouts.borrow_mut().remove(&id) {
            info.timer.clear();
        }
    }

    /// Sends a request, at once, and waits for what it gives, read with `result_schema`. An error answer is an [`McpError`].
    pub fn request<S: SchemaOf>(&self, request: Request, result_schema: S, options: RequestOptions) -> Promise<Result<S::Type>> {
        let answer = self.send_request(request, result_schema.schema(), options);
        spawn(async move { json::from_value(answer.await?) })
    }
    pub(crate) fn send_request(&self, request: Request, schema: Schema, options: RequestOptions) -> Promise<Result<Value>> {
        let failed = |e: Error| Promise::resolved(Err(e));
        let Some(transport) = self.transport() else { return failed(Error::new("Not connected")) };
        if self.options.enforce_strict_capabilities {
            let checked = self.capabilities.assert_capability_for_method(&request.method);
            let checked = checked.and_then(|()| match options.task {
                Some(_) => self.capabilities.assert_task_capability(&request.method),
                None => Ok(()),
            });
            if let Err(e) = checked {
                return failed(e);
            }
        }
        if let Some(reason) = options.signal.as_ref().and_then(AbortSignal::reason) {
            return failed(reason);
        }
        let id = self.next_id.replace(self.next_id.get() + 1);
        let mut params = request.params;
        // Params there were none of come last.
        let place = if params.is_some() { "params" } else { "jsonrpc" };
        if let Some(f) = &options.onprogress {
            self.progress_handlers.borrow_mut().insert(id, f.clone());
            set_meta(&mut params, "progressToken", id.into());
        }
        if let Some(task) = &options.task {
            edit(&mut params, |p| {
                p.insert("task".into(), task.clone());
            });
        }
        if let Some(related) = &options.related_task {
            set_meta(&mut params, RELATED_TASK_META_KEY, related.clone());
        }
        let mut message = Map::from_iter([("method".to_string(), request.method.into()), (place.into(), Value::Null)]);
        message.insert("jsonrpc".into(), JSONRPC_VERSION.into());
        message.insert("id".into(), id.into());
        message.extend(params.map(|p| ("params".into(), p)));

        let answer = Deferred::new();
        let sending = TransportSendOptions {
            related_request_id: options.related_request_id.clone(),
            resumption_token: options.resumption_token.clone(),
            onresumptiontoken: options.onresumptiontoken.clone(),
            auth_info: None,
        };
        let cancel: Rc<dyn Fn(Error)> = {
            let (this, sending, answer) = (self.this.clone(), sending.clone(), answer.clone());
            Rc::new(move |reason: Error| {
                if let Some(p) = this.upgrade() {
                    p.response_handlers.borrow_mut().shift_remove(&id);
                    p.progress_handlers.borrow_mut().remove(&id);
                    p.clear_timeout(id);
                    let params = json!({ "requestId": id, "reason": reason.to_string() });
                    let message = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": params });
                    if let Some(t) = p.transport() {
                        let sending = sending.clone();
                        spawn(async move {
                            if let Err(e) = t.send(message, sending).await {
                                p.error(Error::new(format!("Failed to send cancellation: {e}")));
                            }
                        })
                        .detach();
                    }
                }
                answer.reject(if reason.is::<McpError>() { reason } else { McpError::new(ErrorCode::RequestTimeout, &reason).into() });
            })
        };
        let (signal, settle) = (options.signal.clone(), answer.clone());
        let respond: Respond = Rc::new(move |response| {
            if signal.as_ref().is_some_and(AbortSignal::aborted) {
                return;
            }
            settle.resolve(response.and_then(|result| Ok(schema.safe_parse(result)?)));
        });
        self.response_handlers.borrow_mut().insert(id, respond);
        if let Some(signal) = &options.signal {
            let cancel = cancel.clone();
            // For as long as the signal lives: aborted later, the other side is told all the same.
            signal.on_abort(move |reason| cancel(reason.clone()));
        }
        let timeout = options.timeout.unwrap_or(DEFAULT_REQUEST_TIMEOUT_MSEC);
        self.setup_timeout(id, &options, Rc::new(move || {
            cancel(McpError::new(ErrorCode::RequestTimeout, "Request timed out").with_data(json!({ "timeout": timeout })).into());
        }));
        let sent: LocalBoxFuture<'static, Result<()>> = match related_task_id(options.related_task.as_ref()) {
            Some(_) => Box::pin(async { Err(no_task_queue()) }),
            None => Box::pin(async move { transport.send(Value::Object(message), sending).await }),
        };
        let (this, settle) = (self.this.clone(), answer.clone());
        spawn(async move {
            if let Err(e) = sent.await {
                if let Some(p) = this.upgrade() {
                    p.clear_timeout(id);
                }
                settle.reject(e);
            }
        })
        .detach();
        answer.promise()
    }

    /// Sends a notification.
    pub async fn notification(&self, notification: Notification) -> Result<()> {
        self.notification_with(notification, NotificationOptions::default()).await
    }
    pub async fn notification_with(&self, notification: Notification, options: NotificationOptions) -> Result<()> {
        let transport = self.transport().ok_or_else(|| Error::new("Not connected"))?;
        self.capabilities.assert_notification_capability(&notification.method)?;
        if related_task_id(options.related_task.as_ref()).is_some() {
            return Err(no_task_queue());
        }
        let related = options.related_request_id.as_ref().filter(|id| **id != 0.into() && **id != "".into());
        let simple = notification.params.is_none() && related.is_none() && options.related_task.is_none();
        let sending = TransportSendOptions { related_request_id: options.related_request_id, ..TransportSendOptions::default() };
        let method = notification.method.clone();
        let mut message = Some(json::to_value(&notification));
        edit(&mut message, |m| {
            m.insert("jsonrpc".into(), JSONRPC_VERSION.into());
        });
        let message = message.unwrap_or_default();
        if !simple || !self.options.debounced_notification_methods.contains(&method) {
            return transport.send(message, sending).await;
        }
        if !self.debounced.borrow_mut().insert(method.clone()) {
            return Ok(());
        }
        let this = self.this.clone();
        spawn(async move {
            after_microtasks(1).await;
            let Some(p) = this.upgrade() else { return };
            p.debounced.borrow_mut().remove(&method);
            // Closed since, or connected elsewhere.
            if let Some(t) = p.transport()
                && let Err(e) = t.send(message, sending).await
            {
                p.error(e);
            }
        })
        .detach();
        Ok(())
    }

    /// Answers the requests `request_schema` reads, in place of whoever did. The result is any object that serialises. An error
    /// is answered with its `code` and `data` when the code is a number (an [`McpError`]), else as an internal error. Fails
    /// when the capability for the method was not declared.
    pub fn set_request_handler<S, R, F>(&self, request_schema: S, handler: impl Fn(S::Type, RequestHandlerExtra) -> F + 'static) -> Result<()>
    where
        S: SchemaOf,
        R: Serialize,
        F: Future<Output = Result<R>> + 'static,
    {
        let method = method_of(request_schema.schema())?;
        self.capabilities.assert_request_handler_capability(method)?;
        self.insert_request_handler(method, request_handler(request_schema, handler));
        Ok(())
    }
    pub(crate) fn insert_request_handler(&self, method: &str, handler: RequestHandler) {
        self.request_handlers.borrow_mut().insert(method.into(), handler);
    }
    pub fn remove_request_handler(&self, method: &str) {
        self.request_handlers.borrow_mut().remove(method);
    }
    /// Fails when there is one already.
    pub fn assert_can_set_request_handler(&self, method: &str) -> Result<()> {
        if self.request_handlers.borrow().contains_key(method) {
            return Err(Error::new(format!("A request handler for {method} already exists, which would be overridden")));
        }
        Ok(())
    }
    /// Hears the notifications `notification_schema` reads, in place of whoever did. A schema without a `method` hears none.
    pub fn set_notification_handler<S, F>(&self, notification_schema: S, handler: impl Fn(S::Type) -> F + 'static)
    where
        S: SchemaOf,
        F: Future<Output = Result<()>> + 'static,
    {
        let schema = notification_schema.schema();
        let Ok(method) = method_of(schema) else { return };
        let handler = Rc::new(handler);
        let entry: NotificationHandler = Rc::new(move |notification| {
            let handler = handler.clone();
            Box::pin(async move { handler(json::from_value(schema.safe_parse(&notification)?)?).await })
        });
        self.notification_handlers.borrow_mut().insert(method.into(), entry);
    }
    pub fn remove_notification_handler(&self, method: &str) {
        self.notification_handlers.borrow_mut().remove(method);
    }
}

pub(crate) fn method_of(schema: Schema) -> Result<&'static str> {
    schema.method().ok_or_else(|| Error::new("Schema is missing a method literal"))
}
pub(crate) fn request_handler<S, R, F>(schema: S, handler: impl Fn(S::Type, RequestHandlerExtra) -> F + 'static) -> RequestHandler
where
    S: SchemaOf,
    R: Serialize,
    F: Future<Output = Result<R>> + 'static,
{
    let handler = Rc::new(handler);
    Rc::new(move |request, extra| {
        let handler = handler.clone();
        Box::pin(async move { handler(json::from_value(schema.schema().safe_parse(&request)?)?, extra).await.map(|r| json::to_value(&r)) })
    })
}
/// `error` of an error response.
fn error_object(e: &Error) -> Value {
    let code = e.prop("code").and_then(json::num).filter(|n| rt::num::is_safe_integer(*n));
    let mut error = json!({ "code": code.map_or(ErrorCode::InternalError.into(), json::number), "message": e.message() });
    if let (Some(data), Some(map)) = (e.prop("data"), error.as_object_mut()) {
        map.insert("data".into(), data.clone());
    }
    error
}
fn no_task_queue() -> Error {
    Error::new("Cannot enqueue task message: taskStore and taskMessageQueue are not configured")
}
fn related_task_id(task: Option<&Value>) -> Option<&str> {
    task?.get("taskId")?.as_str().filter(|id| !id.is_empty())
}
/// `params = { ...params, …f }`.
fn edit(params: &mut Option<Value>, f: impl FnOnce(&mut Map<String, Value>)) {
    let mut map = match params.take() {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    f(&mut map);
    *params = Some(Value::Object(map));
}
/// `params = { ...params, _meta: { ...params._meta, [key]: value } }`.
fn set_meta(params: &mut Option<Value>, key: &str, value: Value) {
    edit(params, |p| {
        let mut meta = p.get("_meta").cloned();
        edit(&mut meta, |m| {
            m.insert(key.into(), value);
        });
        p.extend(meta.map(|m| ("_meta".into(), m)));
    });
}
/// `{ ...base, ...additional }`, an object in both being merged the same way.
pub fn merge_capabilities(base: &Value, additional: &Value) -> Value {
    let mut out = base.as_object().cloned().unwrap_or_default();
    for (key, value) in additional.as_object().into_iter().flatten() {
        match out.get_mut(key) {
            Some(Value::Object(old)) if value.is_object() => json::spread(old, value),
            _ => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(out)
}
