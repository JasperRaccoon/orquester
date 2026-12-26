//! Port of apps/daemon/src/agent-host/adapters/mcp-app-capture.ts
//!
//! MCP Apps: the capture both exposing adapters share (spec 2026-10-14 §3).
//!
//! When a provider reports a completed MCP tool call whose tool names a `ui://` resource, the adapter reads the resource through the provider's
//! own MCP client, stores the prepared document as a thread attachment and writes the [`McpAppReference`] on the call's completed row
//! (`data.mcpApp`).
//!
//! The read is a round trip to the user's MCP server, so the completion waits for it, and so does every frame after it ([`McpAppFrameHold`]):
//! the row keeps its place in the log, ahead of the reply that follows it and of the turn's end, as it would have without an app. The wait is
//! bounded (`MCP_APP_CAPTURE_TIMEOUT_MS`); a capture that fails or times out leaves an ordinary tool row, and a session's teardown lets go at
//! once.
//!
//! Ported in spirit from T3 Code (MIT): `CodexAdapterV2.ts` `captureMcpApp` / `terminalizeMcpAppCaptures`, which hold the ITEM open instead;
//! Orquester's log is append-only, so it is the frames that wait.
use indexmap::IndexMap;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterLogger, ResolveAttachmentPath, StoreAttachment, StoreAttachmentInput};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    MCP_APP_CAPTURE_TIMEOUT_MS, McpAppDocument, McpAppReference, mcp_app_file_name, read_mcp_app_document, read_mcp_app_reference,
};
use rt::abort::{AbortController, AbortSignal};
use rt::json::{self, Value};
use rt::time::now_ms;
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

/// One held frame, run again through its handler.
type Replay = Box<dyn FnOnce() -> Result<()>>;

/// Holds a session's inbound frames while one capture runs, then replays them in arrival order. Every handler that turns a frame into rows
/// offers it here first; one that waits is replayed through the same handler later. Replays and `finish` may call back into the hold.
pub struct McpAppFrameHold {
    holding: Cell<bool>,
    closed: Cell<bool>,
    held: RefCell<Vec<Replay>>,
    abandon: RefCell<Option<Rc<dyn Fn()>>>,
    on_error: Box<dyn Fn(Error)>,
}

impl McpAppFrameHold {
    /// `on_error` gets what a replayed frame or a `finish` failed with; `|_| {}` is TS's default.
    pub fn new(on_error: impl Fn(Error) + 'static) -> Rc<Self> {
        Rc::new(Self {
            holding: Cell::new(false),
            closed: Cell::new(false),
            held: RefCell::default(),
            abandon: RefCell::default(),
            on_error: Box::new(on_error),
        })
    }

    /// Whether [`offer`](Self::offer) would keep a frame now. Lets a handler clone the frame for its replay only when it has to wait.
    pub fn is_holding(&self) -> bool {
        self.holding.get()
    }

    /// True when the frame must wait: `replay` then runs it, in order, after the capture. False drops `replay` unrun, and the caller handles
    /// the frame itself.
    pub fn offer(&self, replay: impl FnOnce() -> Result<()> + 'static) -> bool {
        if !self.holding.get() {
            return false;
        }
        self.held.borrow_mut().push(Box::new(replay));
        true
    }

    /// [`offer`](Self::offer) for a frame whose handler answers (a server request): resolves with its answer. `run` is called before this
    /// returns when nothing is held.
    pub fn offer_async<T, F>(&self, run: impl FnOnce() -> F + 'static) -> Promise<Result<T>>
    where
        T: Clone + 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        if !self.is_holding() {
            return rt::spawn(run());
        }
        let answer = Deferred::new();
        let promise = answer.promise();
        self.offer(move || {
            rt::spawn(async move {
                answer.resolve(run().await);
            })
            .detach();
            Ok(())
        });
        promise
    }

    /// False once the session tore down (nothing may wait any more), and while a capture runs.
    pub fn can_capture(&self) -> bool {
        !self.closed.get() && !self.holding.get()
    }

    /// Hold every later frame while `work` runs, then hand its value to `finish`, which writes the held completion, and replay what waited.
    /// `work` failing, or the hold being [`close`](Self::close)d first, finishes with `None`: the call then completes as it would have without
    /// an app. `work` starts before this returns and gets a signal that aborts on `close`; `finish` never runs before this returns.
    pub fn hold<T, F>(self: &Rc<Self>, work: impl FnOnce(AbortSignal) -> F, finish: impl FnOnce(Option<T>) -> Result<()> + 'static)
    where
        T: Clone + 'static,
        F: Future<Output = Result<Option<T>>> + 'static,
    {
        let controller = AbortController::new();
        self.holding.set(true);
        let finish = Rc::new(Cell::new(Some(finish)));
        let settle = move |hold: &Self, value: Option<T>| {
            let Some(finish) = finish.take() else { return };
            hold.abandon.take();
            if let Err(error) = finish(value) {
                (hold.on_error)(error);
            }
            hold.release();
        };
        let (signal, hold, abandoned) = (controller.signal(), Rc::downgrade(self), settle.clone());
        self.abandon.replace(Some(Rc::new(move || {
            controller.abort_with(Error::new("the session is closing"));
            if let Some(hold) = hold.upgrade() {
                abandoned(&hold, None);
            }
        })));
        let pending = rt::spawn(work(signal));
        let hold = self.clone();
        rt::spawn(async move {
            // Work that ended at once still finishes after this call returned, as a promise's `then` does.
            rt::promise::after_microtasks(1).await;
            settle(&hold, pending.await.unwrap_or(None));
        })
        .detach();
    }

    /// The session is tearing down: a capture in flight finishes without its app, every held frame replays NOW (synchronously, before the
    /// teardown's own rows) and nothing waits again.
    pub fn close(&self) {
        self.closed.set(true);
        let abandon = self.abandon.borrow().clone();
        if let Some(abandon) = abandon {
            abandon();
            return;
        }
        self.release();
    }

    fn release(&self) {
        self.holding.set(false);
        let mut queue = self.held.take().into_iter();
        while queue.len() > 0 {
            if self.holding.get() {
                // A replayed frame started a capture of its own: the rest wait for it, still ahead of anything that arrives later.
                self.held.borrow_mut().splice(0..0, queue);
                return;
            }
            if let Some(Err(error)) = queue.next().map(|replay| replay()) {
                (self.on_error)(error);
            }
        }
    }
}

/// How long a session reuses an app's snapshot without reading its resource again.
pub const MCP_APP_READ_CACHE_MS: i64 = 5 * 60_000;
/// How long a session reuses a server's tool listing for an app's requests.
pub const MCP_APP_TOOLS_CACHE_MS: i64 = 30_000;

/// A small per-session cache with a time-to-live, bounded: what a session read recently (an app's snapshot reference by server + URI, a
/// server's tools), so a burst of app calls neither pauses the stream again nor lists the same server twice. Dropped with its session;
/// [`clear`](Self::clear) when the provider says it changed.
pub struct McpAppSessionCache<T> {
    /// Each value with the time it was set (ms).
    entries: RefCell<IndexMap<String, (T, i64)>>,
    ttl_ms: i64,
}

impl<T: Clone> McpAppSessionCache<T> {
    /// An empty cache whose entries live `ttl_ms`.
    pub fn new(ttl_ms: i64) -> Self {
        Self { entries: RefCell::default(), ttl_ms }
    }

    /// The value set under `key` less than the time-to-live ago.
    pub fn get(&self, key: &str) -> Option<T> {
        let mut entries = self.entries.borrow_mut();
        let (value, at) = entries.get(key)?;
        if now_ms() - at >= self.ttl_ms {
            entries.shift_remove(key);
            return None;
        }
        Some(value.clone())
    }

    /// Sets `key` as the newest entry; the oldest are forgotten over 64.
    pub fn set(&self, key: impl Into<String>, value: T) {
        remember(&mut self.entries.borrow_mut(), key.into(), (value, now_ms()), 64);
    }

    /// Forgets everything.
    pub fn clear(&self) {
        self.entries.borrow_mut().clear();
    }
}

/// Sets `key` as the newest entry; the oldest are forgotten over `limit`.
fn remember<V>(entries: &mut IndexMap<String, V>, key: String, value: V, limit: usize) {
    entries.shift_remove(&key);
    entries.insert(key, value);
    while entries.len() > limit {
        entries.shift_remove_index(0);
    }
}

/// The call [`mcp_app_reference_for_call`] makes a snapshot's reference for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpAppReferenceCall<'a> {
    pub server: &'a str,
    pub tool: &'a str,
    pub resource_uri: &'a str,
}

/// A snapshot read for one call, as THIS call's reference: the cache is keyed by server + URI, and two tools of a server can share one `ui://`
/// resource, so every field the row's own-call check compares (server, tool, resource) is this call's; the snapshot, its CSP and permissions
/// are the shared part.
pub fn mcp_app_reference_for_call(snapshot: &McpAppReference, call: McpAppReferenceCall<'_>) -> McpAppReference {
    McpAppReference {
        server: call.server.to_owned(),
        tool: call.tool.to_owned(),
        resource_uri: call.resource_uri.to_owned(),
        ..snapshot.clone()
    }
}

/// What [`McpAppSnapshotStore::store`] uses of an [`AdapterContext`].
#[derive(Clone)]
pub struct McpAppSnapshotContext {
    pub store_attachment: Option<StoreAttachment>,
    pub resolve_attachment_path: ResolveAttachmentPath,
}

impl From<&AdapterContext> for McpAppSnapshotContext {
    fn from(context: &AdapterContext) -> Self {
        Self { store_attachment: context.store_attachment.clone(), resolve_attachment_path: context.resolve_attachment_path.clone() }
    }
}

/// The prepared document [`McpAppSnapshotStore::store`] stores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpAppSnapshotInput {
    pub thread_id: String,
    pub server: String,
    pub resource_uri: String,
    /// The attachment's file name.
    pub name: String,
    pub html: String,
}

/// The snapshots an adapter already stored, by thread + server + URI + the prepared document's SHA-256: an app called again with an unchanged
/// document reuses its attachment rather than storing another copy (≤ 5 MiB each). A remembered id is reused only while the thread still
/// resolves it: a revert's sweep may have removed it. Bounded, oldest forgotten first. Shared by an adapter's sessions as an `Rc`.
#[derive(Default)]
pub struct McpAppSnapshotStore {
    stored: RefCell<IndexMap<String, String>>,
}

impl McpAppSnapshotStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// The attachment id of the document: the one already stored while the thread still has it, else a new one. Fails when the context has no
    /// attachment store or storing fails.
    pub async fn store(&self, context: &McpAppSnapshotContext, input: McpAppSnapshotInput) -> Result<String> {
        let Some(store) = &context.store_attachment else { return Err(Error::new("no attachment store")) };
        let hash = rt::crypto::sha256_hex(&input.html);
        let key = [input.thread_id.as_str(), &input.server, &input.resource_uri, &hash].join("\0");
        let known = self.stored.borrow().get(&key).cloned();
        if let Some(known) = known {
            if (context.resolve_attachment_path)(&input.thread_id, &known).await.is_ok() {
                remember(&mut self.stored.borrow_mut(), key, known.clone(), 256);
                return Ok(known);
            }
            self.stored.borrow_mut().shift_remove(&key);
        }
        let attachment_id = store(&input.thread_id, html_attachment(input.name, input.html)).await?;
        remember(&mut self.stored.borrow_mut(), key, attachment_id.clone(), 256);
        Ok(attachment_id)
    }
}

/// The attachment a prepared document is stored as.
fn html_attachment(name: String, html: String) -> StoreAttachmentInput {
    StoreAttachmentInput { name, mime_type: "text/html".to_owned(), bytes: html, encoding: None }
}

/// What [`capture_mcp_app`] uses of an [`AdapterContext`].
#[derive(Clone)]
pub struct McpAppCaptureContext {
    pub store_attachment: Option<StoreAttachment>,
    pub logger: Rc<dyn AdapterLogger>,
    /// Without it every capture stores.
    pub resolve_attachment_path: Option<ResolveAttachmentPath>,
}

impl From<&AdapterContext> for McpAppCaptureContext {
    fn from(context: &AdapterContext) -> Self {
        Self {
            store_attachment: context.store_attachment.clone(),
            logger: context.logger.clone(),
            resolve_attachment_path: Some(context.resolve_attachment_path.clone()),
        }
    }
}

/// `resources/read` through the provider's MCP client: the result's `contents`.
pub type McpAppRead = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Value>>>;

/// [`capture_mcp_app`]'s input.
#[derive(Clone)]
pub struct McpAppCaptureInput {
    pub context: McpAppCaptureContext,
    /// Reuses an unchanged document's attachment; without it every capture stores.
    pub snapshots: Option<Rc<McpAppSnapshotStore>>,
    pub thread_id: String,
    pub server: String,
    pub tool: String,
    pub resource_uri: String,
    /// Called once.
    pub read: McpAppRead,
    pub signal: AbortSignal,
}

/// Read, prepare and store one app's document; the reference, or `None` when there is no app to show (not an MCP App document, over 5 MiB, a
/// read that failed or timed out, no attachment store). Never fails.
pub async fn capture_mcp_app(input: McpAppCaptureInput) -> Option<McpAppReference> {
    let McpAppCaptureInput { context, snapshots, thread_id, server, tool, resource_uri, read, signal } = input;
    let store = context.store_attachment?;
    let warn = |message: &str, error: Option<&Error>| {
        let mut detail = json!({ "threadId": thread_id, "server": server, "resourceUri": resource_uri });
        if let Some(error) = error {
            detail["error"] = error.message().into();
        }
        context.logger.warn(message, Some(detail.into()));
    };
    let options = DeadlineOptions::new("mcp app resource read", MCP_APP_CAPTURE_TIMEOUT_MS).signal(signal.clone());
    let contents = match with_deadline(read(), options).await {
        Ok(contents) => contents,
        Err(error) => {
            warn("agent-host: an MCP app's resource could not be read; showing a plain tool row", Some(&error));
            return None;
        }
    };
    let (html, csp, permissions, prefers_border) = match read_mcp_app_document(&contents, &resource_uri) {
        McpAppDocument::Document { html, csp, permissions, prefers_border } => (html, csp, permissions, prefers_border),
        McpAppDocument::TooLarge => {
            warn("agent-host: an MCP app's document is over 5 MiB; showing a plain tool row", None);
            return None;
        }
        McpAppDocument::None => {
            warn("agent-host: an MCP app's resource holds no app document; showing a plain tool row", None);
            return None;
        }
    };
    if signal.aborted() {
        return None;
    }
    let name = mcp_app_file_name(&tool);
    let stored = match (snapshots, context.resolve_attachment_path) {
        (Some(snapshots), Some(resolve_attachment_path)) => {
            let context = McpAppSnapshotContext { store_attachment: Some(store), resolve_attachment_path };
            let (thread_id, server, resource_uri) = (thread_id.clone(), server.clone(), resource_uri.clone());
            snapshots.store(&context, McpAppSnapshotInput { thread_id, server, resource_uri, name, html }).await
        }
        _ => store(&thread_id, html_attachment(name, html)).await,
    };
    let attachment_id = match stored {
        Ok(attachment_id) => attachment_id,
        Err(error) => {
            warn("agent-host: an MCP app's document could not be stored; showing a plain tool row", Some(&error));
            return None;
        }
    };
    // Validated like any reader does: an id the store answered in another shape would never be framed, so the row is better left plain. A
    // document stored for a session that closed meanwhile is unreferenced and goes with the attachment sweep's grace.
    let reference = McpAppReference { attachment_id, server, tool, resource_uri, csp, permissions, prefers_border };
    read_mcp_app_reference(&json::to_value(&reference))
}

#[cfg(test)]
#[path = "mcp_app_capture_test.rs"]
mod mcp_app_capture_test;
