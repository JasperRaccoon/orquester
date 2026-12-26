//! Port of apps/daemon/src/agent-host/adapters/mcp-app-capture.test.ts
//!
//! MCP Apps' shared capture (spec 2026-10-14 §3): the frame hold that keeps a captured call's row in its place, and the read → prepare → store
//! step.
use super::*;
use indexmap::IndexSet;
use orq_agent_host_boxes_1::agent_host::adapter::LogDetail;
use orq_api_agent_chat_13::api_pkg::agent_chat::MCP_APP_MAX_HTML_BYTES;
use rt::promise::tick;
use rt::time::{advance, mock_now};

const STORED_ID: &str = "thread_1-0f8fad5b-d9cb-469f-a165-70867728950e-html";

type Capture = Deferred<Result<Option<String>>>;

fn capture() -> Capture {
    Deferred::new()
}
fn app(value: &str) -> Result<Option<String>> {
    Ok(Some(value.to_owned()))
}

/// The lines a test's callbacks wrote, in order.
#[derive(Clone, Default)]
struct Log(Rc<RefCell<Vec<String>>>);
impl Log {
    fn push(&self, line: impl Into<String>) {
        self.0.borrow_mut().push(line.into());
    }
    /// A frame that writes `line`.
    fn frame(&self, line: &str) -> impl FnOnce() -> Result<()> + 'static {
        let (log, line) = (self.clone(), line.to_owned());
        move || {
            log.push(line);
            Ok(())
        }
    }
    /// A `finish` that writes `line`, whatever the value.
    fn finish(&self, line: &str) -> impl FnOnce(Option<String>) -> Result<()> + 'static {
        let write = self.frame(line);
        move |_| write()
    }
    /// A `finish` that writes its value, `None` as `undefined`.
    fn value(&self) -> impl FnOnce(Option<String>) -> Result<()> + 'static {
        let log = self.clone();
        move |value| {
            log.push(value.unwrap_or_else(|| "undefined".to_owned()));
            Ok(())
        }
    }
    #[track_caller]
    fn is(&self, expected: &[&str]) {
        assert_eq!(*self.0.borrow(), expected);
    }
}

/// frames wait behind a capture and replay in arrival order after its completion
#[rt::test]
async fn frames_wait_and_replay_in_arrival_order() {
    let hold = McpAppFrameHold::new(|_| {});
    let (log, read) = (Log::default(), capture());
    let (promise, done) = (read.promise(), log.clone());
    hold.hold(
        |_| promise,
        move |value| {
            done.push(format!("completion:{}", value.unwrap_or_default()));
            Ok(())
        },
    );
    for name in ["a", "b"] {
        assert!(hold.offer(log.frame(name)));
    }
    assert!(!hold.can_capture());
    read.resolve(app("app"));
    tick().await;
    log.is(&["completion:app", "a", "b"]);
    assert!(!hold.offer(log.frame("c")), "nothing waits once released");
}

/// a replayed frame that starts a capture keeps the rest waiting, still ahead of later frames
#[rt::test]
async fn a_replayed_frame_that_starts_a_capture_keeps_the_rest_waiting() {
    let hold = McpAppFrameHold::new(|_| {});
    let (log, first, second) = (Log::default(), capture(), capture());
    let promise = first.promise();
    hold.hold(|_| promise, log.finish("first"));
    let (nested, call, promise) = (hold.clone(), log.clone(), second.promise());
    hold.offer(move || {
        call.push("second-call");
        nested.hold(|_| promise, call.finish("second"));
        Ok(())
    });
    hold.offer(log.frame("x"));
    first.resolve(app("1"));
    tick().await;
    log.is(&["first", "second-call"]);
    hold.offer(log.frame("y"));
    second.resolve(app("2"));
    tick().await;
    log.is(&["first", "second-call", "second", "x", "y"]);
}

/// a failed capture completes without a value; close lets go at once and refuses new holds
#[rt::test]
async fn a_failed_capture_completes_and_close_lets_go() {
    let hold = McpAppFrameHold::new(|_| {});
    let values = Log::default();
    hold.hold(|_| async { Err(Error::new("read failed")) }, values.value());
    values.is(&[]);
    tick().await;
    values.is(&["undefined"]);

    let (hang, signal) = (capture(), Rc::new(RefCell::new(None)));
    let (promise, seen, plain) = (hang.promise(), signal.clone(), values.clone());
    hold.hold(
        move |abort| {
            seen.replace(Some(abort));
            promise
        },
        move |value| {
            plain.push(value.unwrap_or_else(|| "plain".to_owned()));
            Ok(())
        },
    );
    let replayed = Log::default();
    hold.offer(replayed.frame("held"));
    hold.close();
    // Synchronously, before the teardown's own rows.
    values.is(&["undefined", "plain"]);
    replayed.is(&["held"]);
    assert!(signal.borrow().as_ref().is_some_and(AbortSignal::aborted));
    assert!(!hold.can_capture());
    hang.resolve(app("late"));
    tick().await;
    // A late value is ignored.
    values.is(&["undefined", "plain"]);
}

/// a server request waits too, and answers once replayed
#[rt::test]
async fn a_server_request_waits_too() {
    let hold = McpAppFrameHold::new(|_| {});
    let read = capture();
    let promise = read.promise();
    hold.hold(|_| promise, |_| Ok(()));
    let answered = Rc::new(Cell::new(false));
    let ran = answered.clone();
    let answer = hold.offer_async(move || async move {
        ran.set(true);
        Ok(42)
    });
    tick().await;
    assert!(!answered.get());
    read.resolve(app("x"));
    assert_eq!(answer.await.unwrap(), 42);
}

/// a replay that throws is reported and never stops the others
#[rt::test]
async fn a_replay_that_fails_is_reported() {
    let (errors, log, read) = (Log::default(), Log::default(), capture());
    let reported = errors.clone();
    let hold = McpAppFrameHold::new(move |error| reported.push(error.message()));
    let promise = read.promise();
    hold.hold(|_| promise, log.finish("done"));
    hold.offer(|| Err(Error::new("bad frame")));
    hold.offer(log.frame("after"));
    read.resolve(app("x"));
    tick().await;
    log.is(&["done", "after"]);
    errors.is(&["bad frame"]);
}

struct Quiet;
impl AdapterLogger for Quiet {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}

/// A store that hands each file to `f`.
fn storing(f: impl Fn(&str, StoreAttachmentInput) -> Result<String> + 'static) -> Option<StoreAttachment> {
    Some(Rc::new(move |thread_id, file| {
        let stored = f(thread_id, file);
        Box::pin(async move { stored })
    }))
}
/// A read that answers one content.
fn reading(contents: Value) -> McpAppRead {
    Rc::new(move || {
        let contents = contents.clone();
        Box::pin(async move { Ok(contents) })
    })
}
fn app_input() -> McpAppCaptureInput {
    McpAppCaptureInput {
        context: McpAppCaptureContext { store_attachment: storing(|_, _| Ok(STORED_ID.to_owned())), logger: Rc::new(Quiet), resolve_attachment_path: None },
        snapshots: None,
        thread_id: "thread-1".to_owned(),
        server: "apps".to_owned(),
        tool: "show_widget".to_owned(),
        resource_uri: "ui://apps/widget.html".to_owned(),
        read: reading(json!([{ "uri": "ui://apps/widget.html", "mimeType": "text/html;profile=mcp-app", "text": "<h1>x</h1>" }])),
        signal: AbortSignal::never(),
    }
}
fn with_store(store_attachment: Option<StoreAttachment>) -> McpAppCaptureInput {
    let input = app_input();
    McpAppCaptureInput { context: McpAppCaptureContext { store_attachment, ..input.context }, ..input }
}

/// stores the prepared document and answers the reference
#[rt::test]
async fn stores_the_prepared_document_and_answers_the_reference() {
    let stored = Rc::new(RefCell::new(String::new()));
    let kept = stored.clone();
    let reference = capture_mcp_app(with_store(storing(move |_, file| {
        kept.replace(file.bytes);
        Ok(STORED_ID.to_owned())
    })))
    .await;
    assert_eq!(
        json::to_value(&reference),
        json!({ "attachmentId": STORED_ID, "server": "apps", "tool": "show_widget", "resourceUri": "ui://apps/widget.html" })
    );
    assert!(stored.borrow().starts_with(r#"<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src 'none';"#));
}

/// answers nothing for a read that fails or times out, a non-app or oversized document, a failed store, no store
#[rt::test(paused)]
async fn answers_nothing_when_there_is_no_app_to_show() {
    let read = |read: McpAppRead| capture_mcp_app(McpAppCaptureInput { read, ..app_input() });
    assert_eq!(read(Rc::new(|| Box::pin(async { Err(Error::new("down")) }))).await, None);

    let pending = rt::spawn(read(Rc::new(|| Box::pin(std::future::pending()))));
    advance(14_999).await;
    assert!(!pending.is_settled(), "the documented 15 s read window has not expired");
    advance(1).await;
    assert_eq!(pending.peek(), Some(None));

    assert_eq!(read(reading(json!([{ "mimeType": "text/html", "text": "<p>" }]))).await, None);
    let oversized = "x".repeat(MCP_APP_MAX_HTML_BYTES + 1);
    assert_eq!(read(reading(json!([{ "mimeType": "text/html;profile=mcp-app", "text": oversized }]))).await, None);
    assert_eq!(capture_mcp_app(with_store(storing(|_, _| Err(Error::new("disk full"))))).await, None);
    assert_eq!(capture_mcp_app(with_store(None)).await, None);
    // A store that answers an id of another shape is never framed.
    assert_eq!(capture_mcp_app(with_store(storing(|_, _| Ok("thread_1-x.txt".to_owned())))).await, None);
}

/// stores nothing once the session closed during the read
#[rt::test]
async fn stores_nothing_once_the_session_closed_during_the_read() {
    let controller = AbortController::new();
    let stores = Rc::new(Cell::new(0));
    let read: Deferred<Result<Value>> = Deferred::new();
    let (count, promise) = (stores.clone(), read.promise());
    let capture = rt::spawn(capture_mcp_app(McpAppCaptureInput {
        signal: controller.signal(),
        read: Rc::new(move || Box::pin(promise.clone())),
        ..with_store(storing(move |_, _| {
            count.set(count.get() + 1);
            Ok(STORED_ID.to_owned())
        }))
    }));
    controller.abort();
    read.resolve(Ok(json!([{ "mimeType": "text/html;profile=mcp-app", "text": "<h1>x</h1>" }])));
    assert_eq!(capture.await, None);
    assert_eq!(stores.get(), 0);
}

/// stores an unchanged document once per thread + server + URI, while the thread still has it
#[rt::test]
async fn stores_an_unchanged_document_once() {
    let snapshots = McpAppSnapshotStore::new();
    let stored = Rc::new(Cell::new(0));
    let live = Rc::new(RefCell::new(IndexSet::new()));
    let (next, kept, resolvable) = (stored.clone(), live.clone(), live.clone());
    let context = McpAppSnapshotContext {
        store_attachment: storing(move |thread_id, _| {
            next.set(next.get() + 1);
            let id = format!("{thread_id}-snap-{}", next.get());
            kept.borrow_mut().insert(id.clone());
            Ok(id)
        }),
        resolve_attachment_path: Rc::new(move |_, id| {
            let path = if resolvable.borrow().contains(id) { Ok(format!("/a/{id}")) } else { Err(Error::new("gone")) };
            Box::pin(async move { path })
        }),
    };
    let input = McpAppSnapshotInput {
        thread_id: "t1".to_owned(),
        server: "apps".to_owned(),
        resource_uri: "ui://apps/w".to_owned(),
        name: "w.html".to_owned(),
        html: "<h1>a</h1>".to_owned(),
    };
    let store = async |input: McpAppSnapshotInput| snapshots.store(&context, input).await.unwrap();
    let first = store(input.clone()).await;
    assert_eq!(store(input.clone()).await, first, "same bytes: the same attachment");
    assert_ne!(store(McpAppSnapshotInput { html: "<h1>b</h1>".to_owned(), ..input.clone() }).await, first, "changed bytes: a new one");
    assert_ne!(store(McpAppSnapshotInput { thread_id: "t2".to_owned(), ..input.clone() }).await, first, "another thread: its own");
    assert_ne!(store(McpAppSnapshotInput { server: "other".to_owned(), ..input.clone() }).await, first, "another server: its own");
    live.borrow_mut().shift_remove(&first);
    let again = store(input.clone()).await;
    assert_ne!(again, first, "a swept snapshot is stored afresh");
    assert_eq!(store(input).await, again);
    assert_eq!(stored.get(), 5);
}

/// capture goes through it when given one
#[rt::test]
async fn capture_goes_through_the_snapshot_store() {
    let stores = Rc::new(Cell::new(0));
    let count = stores.clone();
    let base = McpAppCaptureInput {
        context: McpAppCaptureContext {
            store_attachment: storing(move |_, _| {
                count.set(count.get() + 1);
                Ok(STORED_ID.to_owned())
            }),
            resolve_attachment_path: Some(Rc::new(|_, _| Box::pin(async { Ok("/a".to_owned()) }))),
            logger: Rc::new(Quiet),
        },
        snapshots: Some(Rc::new(McpAppSnapshotStore::new())),
        thread_id: "t1".to_owned(),
        server: "apps".to_owned(),
        tool: "w".to_owned(),
        resource_uri: "ui://apps/w".to_owned(),
        read: reading(json!([{ "mimeType": "text/html;profile=mcp-app", "text": "<h1>x</h1>" }])),
        signal: AbortSignal::never(),
    };
    assert_eq!(capture_mcp_app(base.clone()).await.unwrap().attachment_id, STORED_ID);
    assert_eq!(capture_mcp_app(base).await.unwrap().attachment_id, STORED_ID);
    assert_eq!(stores.get(), 1);
}

/// reuses the tool listing for 30 s, then expires it; clear invalidates it immediately
#[rt::test(paused)]
async fn the_session_cache_expires_after_its_time_to_live() {
    mock_now(0);
    let cache = McpAppSessionCache::new(30_000);
    cache.set("a", "1");
    advance(29_999).await;
    assert_eq!(cache.get("a"), Some("1"));
    advance(1).await;
    assert_eq!(cache.get("a"), None);
    cache.set("c", "3");
    assert_eq!(cache.get("c"), Some("3"));
    cache.clear();
    assert_eq!(cache.get("c"), None);
}
