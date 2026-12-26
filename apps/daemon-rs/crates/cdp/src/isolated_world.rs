//! `cdp/IsolatedWorld.ts` and `cdp/ExecutionContext.ts`: where scripts run.
use crate::Async;
use crate::connection::{CDPSession, CdpCDPSession};
use crate::errors::ThrownValue;
use crate::events::{Subscriptions, once};
use crate::frame::Frame;
use crate::util::{TimeoutSettings, this, wait_timeout};
use crate::value::{JsValue, primitive, text, text_or_empty};
use crate::worker::WebWorker;
use rt::events::Emitter;
use rt::time::set_timeout;
use rt::{Deferred, Error, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// `PuppeteerURL.INTERNAL_URL`.
pub(crate) const INTERNAL_URL: &str = "pptr:internal";

/// Whose world it is.
pub(crate) enum Environment {
    Frame(Weak<Frame>),
    Worker(Weak<WebWorker>),
}

pub(crate) struct IsolatedWorld {
    this: Weak<Self>,
    pub(crate) environment: Environment,
    timeout_settings: Rc<TimeoutSettings>,
    context: RefCell<Option<Rc<ExecutionContext>>>,
    disposed: Cell<bool>,
    on_context: Emitter<Rc<ExecutionContext>>,
    on_disposed: Emitter<()>,
}
impl IsolatedWorld {
    pub(crate) fn new(environment: Environment, timeout_settings: Rc<TimeoutSettings>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            environment,
            timeout_settings,
            context: RefCell::default(),
            disposed: Cell::new(false),
            on_context: Emitter::new(),
            on_disposed: Emitter::new(),
        })
    }
    /// The session its frame or worker is reached through.
    pub(crate) fn client(&self) -> Option<Rc<CdpCDPSession>> {
        match &self.environment {
            Environment::Frame(f) => f.upgrade()?.cdp_client(),
            Environment::Worker(w) => Some(w.upgrade()?.client()),
        }
    }
    fn url(&self) -> String {
        match &self.environment {
            Environment::Frame(f) => f.upgrade().map(|f| f.url()),
            Environment::Worker(w) => w.upgrade().map(|w| w.url()),
        }
        .unwrap_or_default()
    }
    pub(crate) fn set_context(&self, context: Rc<ExecutionContext>) {
        self.drop_context();
        *self.context.borrow_mut() = Some(context.clone());
        self.on_context.emit(&context);
    }
    fn drop_context(&self) {
        let old = self.context.take();
        if let Some(c) = old {
            c.dispose();
        }
    }
    fn on_console_api(&self, event: &Value) {
        match &self.environment {
            Environment::Frame(f) => {
                let page = f.upgrade().and_then(|f| f.manager()).and_then(|m| m.page());
                if let Some(page) = page {
                    page.on_console_api(&this(&self.this), event);
                }
            }
            Environment::Worker(w) => {
                if let Some(w) = w.upgrade() {
                    w.on_console_api(event);
                }
            }
        }
    }
    async fn execution_context(&self) -> Result<Rc<ExecutionContext>> {
        if self.disposed.get() {
            return Err(Error::new(format!(
                "Execution context is not available in detached frame or worker \"{}\" (are you trying to evaluate?)",
                self.url()
            )));
        }
        let now = self.context.borrow().clone();
        if let Some(c) = now {
            return Ok(c);
        }
        let (found, subscriptions) = (Deferred::new(), Subscriptions::default());
        let f = found.clone();
        subscriptions.add(once(&self.on_context, move |c| _ = f.resolve(Ok(c.clone()))));
        let f = found.clone();
        subscriptions.add(once(&self.on_disposed, move |_| _ = f.reject(Error::new("Execution context was destroyed"))));
        let ms = self.timeout_settings.timeout();
        let f = found.clone();
        let timer = (ms != 0).then(|| set_timeout(ms, move || _ = f.reject(wait_timeout(ms))));
        let result = found.promise().await;
        if let Some(t) = timer {
            t.clear();
        }
        result
    }
    /// `realm.evaluate(expression)`.
    pub(crate) fn evaluate(&self, expression: &str) -> Async<JsValue> {
        let (world, expression) = (this(&self.this), with_source_url(expression));
        rt::spawn(async move {
            let context = world.execution_context().await?;
            let params = json!({ "expression": expression, "contextId": context.id, "returnByValue": true, "awaitPromise": true, "userGesture": true });
            context.run("Runtime.evaluate", params).await
        })
    }
    /// `realm.evaluate(fn, ...args)`: the source of a function, and arguments as the protocol's `CallArgument`s.
    pub(crate) fn call(&self, function: &str, arguments: Value) -> Async<JsValue> {
        let (world, function) = (this(&self.this), with_source_url(function));
        rt::spawn(async move {
            let context = world.execution_context().await?;
            let params = json!({
                "functionDeclaration": function, "executionContextId": context.id, "arguments": arguments,
                "returnByValue": true, "awaitPromise": true, "userGesture": true,
            });
            context.run("Runtime.callFunctionOn", params).await
        })
    }
    pub(crate) fn dispose(&self) {
        self.disposed.set(true);
        self.drop_context();
        self.on_disposed.emit(&());
        self.on_disposed.remove_all();
        self.on_context.remove_all();
    }
}
pub(crate) async fn evaluate_in(world: Rc<IsolatedWorld>, function: String, arguments: Value) -> Result<JsValue> {
    world.call(&function, arguments).await
}
/// Names a script, for stack traces, unless it names itself.
fn with_source_url(script: &str) -> String {
    if rt::re!(r"^[\x20\t]*\/\/[@#] sourceURL=\s{0,10}(\S*?)\s{0,10}$", "m").test(script) {
        return script.to_owned();
    }
    format!("{script}\n//# sourceURL=pptr:evaluate;\n")
}

/// `ExecutionContext`: one document's (or worker's) global scope, gone with it.
pub(crate) struct ExecutionContext {
    client: Rc<CdpCDPSession>,
    pub(crate) id: i64,
    world: Weak<IsolatedWorld>,
    subscriptions: Subscriptions,
}
impl ExecutionContext {
    pub(crate) fn new(client: &Rc<CdpCDPSession>, payload: &Value, world: &Rc<IsolatedWorld>) -> Rc<Self> {
        let id = payload.get("id").and_then(Value::as_i64).unwrap_or_default();
        let context = Rc::new(Self { client: client.clone(), id, world: Rc::downgrade(world), subscriptions: Subscriptions::default() });
        let events = client.events();
        let of = move |event: &Value, key: &str| event.get(key).and_then(Value::as_i64) == Some(id);
        let listen = |f: fn(&Self)| {
            let c = Rc::downgrade(&context);
            move || {
                if let Some(c) = c.upgrade() {
                    f(&c);
                }
            }
        };
        let gone = listen(Self::end);
        context.subscriptions.add(events.on("Runtime.executionContextDestroyed", move |e| if of(e, "executionContextId") { gone() }));
        let gone = listen(Self::end);
        context.subscriptions.add(events.on("Runtime.executionContextsCleared", move |_| gone()));
        let w = context.world.clone();
        context.subscriptions.add(events.on("Runtime.consoleAPICalled", move |e| {
            if let Some(w) = w.upgrade().filter(|_| of(e, "executionContextId")) {
                w.on_console_api(e);
            }
        }));
        let gone = listen(Self::end);
        context.subscriptions.add(events.disconnected.on(move |_| gone()));
        context
    }
    fn dispose(&self) {
        self.subscriptions.dispose();
    }
    /// It ended on its own: its world has none until the next.
    fn end(&self) {
        self.dispose();
        if let Some(w) = self.world.upgrade() {
            let mine = w.context.borrow().as_ref().is_some_and(|c| std::ptr::eq(&**c, self));
            if mine {
                let _old = w.context.take();
            }
        }
    }
    async fn run(&self, method: &str, params: Value) -> Result<JsValue> {
        let answer = match self.client.send(method, params).await {
            Ok(a) => a,
            Err(e) => return not_by_value(e),
        };
        if let Some(details) = answer.get("exceptionDetails").filter(|d| !d.is_null()) {
            return Err(evaluation_error(details));
        }
        primitive(answer.get("result").unwrap_or(&Value::Null))
    }
}
/// `rewriteError`.
fn not_by_value(error: Error) -> Result<JsValue> {
    let message = error.message();
    if message.contains("Object reference chain is too long") || message.contains("Object couldn't be returned by value") {
        return Ok(JsValue::Undefined);
    }
    if message.ends_with("Cannot find context with specified id") || message.ends_with("Inspected target navigated or closed") {
        return Err(Error::new("Execution context was destroyed, most likely because of a navigation."));
    }
    Err(error)
}

/// What a script threw.
pub(crate) enum Thrown {
    Error { name: String, message: String },
    Value(JsValue),
}
pub(crate) fn thrown(details: &Value) -> Thrown {
    let Some(exception) = details.get("exception").filter(|e| !e.is_null()) else {
        return Thrown::Error { name: "Error".into(), message: text_or_empty(details, "text").into() };
    };
    let is_error = text(exception, "type") == Some("object") && text(exception, "subtype") == Some("error");
    if !is_error && text(exception, "objectId").is_none() {
        return Thrown::Value(primitive(exception).unwrap_or_default());
    }
    // `getErrorDetails`: the description without the frames `stackTrace` has.
    let description = exception.get("description").and_then(Value::as_str);
    let mut lines: Vec<&str> = description.map(|d| d.split("\n    at ").collect()).unwrap_or_default();
    let frames = details.pointer("/stackTrace/callFrames").and_then(Value::as_array).map_or(0, Vec::len) as i64;
    let size = frames.min(lines.len() as i64 - 1);
    // `lines.splice(-size, size)`: with a size of -1 (no description) or 0 it takes nothing.
    lines.truncate(lines.len() - size.max(0) as usize);
    let name = text_or_empty(exception, "className").to_owned();
    let mut message = lines.join("\n");
    if !name.is_empty()
        && let Some(rest) = message.strip_prefix(&format!("{name}: ")) {
            message = rest.to_owned();
        }
    Thrown::Error { name, message }
}
fn evaluation_error(details: &Value) -> Error {
    match thrown(details) {
        Thrown::Error { name, message } => Error::named(name, message),
        Thrown::Value(v) => ThrownValue(v).into(),
    }
}
