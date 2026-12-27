//! Port of `@modelcontextprotocol/sdk/server/streamableHttp.js`, and of `@hono/node-server`'s `getRequestListener` (1.19),
//! which it stands on.
use super::web_standard_streamable_http::{HandleRequestOptions, HttpRequest, ReadJson, StreamableHTTPServerTransportOptions, WebStandardStreamableHTTPServerTransport};
use crate::shared::transport::{Callbacks, Transport, TransportSendOptions};
use crate::types::{JSONRPCMessage, RequestId};
use async_trait::async_trait;
use bytes::Bytes;
use futures::future::{Either, select};
use rt::buffer::TextDecoder;
use rt::fetch::{Headers, Reader, Response};
use rt::http::{HeaderValue, HeadersInit, HttpHeaders, IncomingMessage, ServerResponse};
use rt::json::{self, Value};
use rt::promise::after_microtasks;
use rt::time::{set_timeout, sleep};
use rt::url::Url;
use rt::{Deferred, Error, Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `StreamableHTTPServerTransport`: Streamable HTTP over `node:http`.
pub struct StreamableHTTPServerTransport {
    web: Rc<WebStandardStreamableHTTPServerTransport>,
}
impl StreamableHTTPServerTransport {
    /// `new StreamableHTTPServerTransport(options)`.
    pub fn new(options: StreamableHTTPServerTransportOptions) -> Rc<Self> {
        Rc::new(Self { web: WebStandardStreamableHTTPServerTransport::new(options) })
    }
    /// `transport.handleRequest(req, res, parsedBody)`: answers an HTTP request, once the transport is connected. `parsed_body`
    /// is the body if it was read already; `Some(Value::Null)` is one that is `null`. Done when the answer is written, or when
    /// the transport was closed before there was one (the SDK never is, then); a failure is an answer without a body, 500.
    pub async fn handle_request(&self, req: &IncomingMessage, res: &ServerResponse, parsed_body: Option<Value>) {
        self.handle_request_with(req, res, HandleRequestOptions { parsed_body, auth_info: None }).await;
    }
    /// [`Self::handle_request`], with what is `req.auth` in the SDK.
    pub async fn handle_request_with(&self, req: &IncomingMessage, res: &ServerResponse, options: HandleRequestOptions) {
        let request = match new_request(req) {
            Ok(request) => {
                clean_up_incoming(req, res);
                request
            }
            // Before there is a `Request`, whatever is wrong is the client's.
            Err(_) => return respond(Response::new((), 400), res).await,
        };
        match self.web.handle_request(request, options).await {
            Ok(Some(response)) => respond(Ok(response), res).await,
            Ok(None) => {}
            Err(e) => respond(Response::new((), if e.name() == "TimeoutError" { 504 } else { 500 }), res).await,
        }
    }
    /// Ends the stream of a request, so that the client comes back for the rest (it polls).
    pub fn close_sse_stream(&self, request_id: &RequestId) {
        self.web.close_sse_stream(request_id);
    }
    /// The same for the stream of a GET.
    pub fn close_standalone_sse_stream(&self) {
        self.web.close_standalone_sse_stream();
    }
}
#[async_trait(?Send)]
impl Transport for StreamableHTTPServerTransport {
    async fn start(&self) -> Result<()> {
        self.web.start().await
    }
    async fn send(&self, message: JSONRPCMessage, options: TransportSendOptions) -> Result<()> {
        self.web.send(message, options).await
    }
    async fn close(&self) -> Result<()> {
        self.web.close().await
    }
    fn callbacks(&self) -> &Callbacks {
        self.web.callbacks()
    }
    fn session_id(&self) -> Option<String> {
        self.web.session_id()
    }
}

fn new_request(incoming: &IncomingMessage) -> Result<HttpRequest> {
    let path = incoming.url();
    let url = if path.starts_with("http://") || path.starts_with("https://") {
        Url::parse(&path)?
    } else {
        let host = incoming.header("host").filter(|h| !h.is_empty()).ok_or_else(|| Error::new("Missing host header"))?;
        let scheme = if incoming.socket().is_some_and(|s| s.encrypted()) { "https" } else { "http" };
        let url = Url::parse(&format!("{scheme}://{host}{path}"))?;
        let name = match host.rsplit_once(':') {
            Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => &host,
        };
        if url.hostname().chars().count() != host.chars().count() && url.hostname() != name {
            return Err(Error::new("Invalid host header"));
        }
        url
    };
    let raw = incoming.raw_headers();
    let pairs = raw.chunks_exact(2).filter(|p| !p[0].starts_with(':'));
    let headers = Headers::new(HeadersInit::List(pairs.map(|p| (p[0].clone(), HeaderValue::from(p[1].as_str()))).collect()))?;
    let body = incoming.clone();
    let json: ReadJson = Rc::new(move || {
        let body = body.clone();
        Box::pin(async move { json::parse(&TextDecoder::new().decode(&body.as_readable().collect_bytes().await?)?) })
    });
    Ok(HttpRequest { method: Some(incoming.method()).filter(|m| !m.is_empty()).unwrap_or_else(|| "GET".into()), url: url.href().into(), headers, json })
}

/// `autoCleanupIncoming`: a body nobody read is read away after the answer, or its connection could not be used again.
fn clean_up_incoming(incoming: &IncomingMessage, outgoing: &ServerResponse) {
    if matches!(incoming.method().as_str(), "GET" | "HEAD") {
        return;
    }
    let ended = Rc::new(Cell::new(false));
    let at_end = ended.clone();
    incoming.as_readable().on_end(move || at_end.set(true));
    let drain = {
        let (incoming, draining) = (incoming.downgrade(), Cell::new(false));
        Rc::new(move || {
            if let Some(incoming) = incoming.upgrade().filter(|i| !ended.get() && !i.as_readable().destroyed())
                && !draining.replace(true)
            {
                drain_incoming(&incoming);
            }
        })
    };
    let finish = drain.clone();
    outgoing.on_finish(move || finish());
    outgoing.on_close(move || {
        let drain = drain.clone();
        set_timeout(0, move || {
            set_timeout(0, move || drain());
        });
    });
}
/// For so long, in ms, and so much.
const DRAIN_TIMEOUT: i64 = 500;
const MAX_DRAIN_BYTES: usize = 64 * 1024 * 1024;
fn drain_incoming(incoming: &IncomingMessage) {
    let body = incoming.as_readable();
    let subscriptions = Rc::new(RefCell::new(vec![]));
    let timer = Rc::new(RefCell::new(None));
    let clean_up = {
        let (subscriptions, timer) = (subscriptions.clone(), timer.clone());
        Rc::new(move || {
            if let Some(timer) = timer.take() {
                rt::time::Timer::clear(&timer);
            }
            for s in subscriptions.take() {
                rt::events::Subscription::off(&s);
            }
        })
    };
    let force_close = {
        let (clean_up, incoming) = (clean_up.clone(), incoming.downgrade());
        Rc::new(move || {
            clean_up();
            if let Some(socket) = incoming.upgrade().and_then(|i| i.socket()).filter(|s| !s.destroyed()) {
                socket.destroy_soon();
            }
        })
    };
    let close = force_close.clone();
    let started = set_timeout(DRAIN_TIMEOUT, move || close()).unref();
    *timer.borrow_mut() = Some(started);
    let (read, at_end, at_error) = (Cell::new(0), clean_up.clone(), clean_up);
    let listeners = [
        body.on_data(move |chunk| {
            read.set(read.get() + chunk.len());
            if read.get() > MAX_DRAIN_BYTES {
                force_close();
            }
        }),
        body.on_end(move || at_end()),
        body.on_error(move |_| at_error()),
    ];
    subscriptions.borrow_mut().extend(listeners);
    body.resume();
}

async fn respond(response: Result<Response>, outgoing: &ServerResponse) {
    let result = match response {
        Ok(response) => write_response(&response, outgoing).await,
        Err(e) => Err(e),
    };
    // `handleResponseError`.
    if let Err(e) = result {
        if e.code() == Some("ERR_STREAM_PREMATURE_CLOSE") {
            println!("The user aborted a request.");
            return;
        }
        eprintln!("{e}");
        if !outgoing.headers_sent() {
            let _ = outgoing.write_head(500, HeadersInit::List(vec![("Content-Type".into(), "text/plain".into())]));
        }
        outgoing.end_with(format!("Error: {}", e.message()));
        outgoing.destroy_with(e);
    }
}
type Read = Promise<Result<Option<Bytes>>>;
async fn write_response(response: &Response, outgoing: &ServerResponse) -> Result<()> {
    let mut headers = HttpHeaders::default();
    for (name, value) in response.headers().iter() {
        headers.set(name, value);
    }
    if !headers.has("content-type") {
        headers.set("content-type", "text/plain; charset=UTF-8");
    }
    let status = i64::from(response.status());
    let Some(body) = response.body() else {
        outgoing.write_head(status, headers)?;
        outgoing.end();
        return Ok(());
    };
    let reader = body.get_reader()?;
    let (mut values, mut done, mut reading): (Vec<Bytes>, bool, Option<Read>) = (vec![], false, None);
    // What is there at once goes out in one, with its length if that is all.
    let (mut i, mut reads) = (0, 2);
    while i < reads {
        let read = reading.get_or_insert_with(|| reader.read()).clone();
        if !read.is_settled() {
            after_microtasks(3).await;
        }
        match read.peek() {
            None if i == 1 => {
                sleep(0).await;
                reads = 3;
            }
            None => break,
            Some(chunk) => {
                reading = None;
                match chunk {
                    Ok(Some(chunk)) => values.push(chunk),
                    other => {
                        if let Err(e) = other {
                            eprintln!("{e}");
                        }
                        done = true;
                        break;
                    }
                }
            }
        }
        i += 1;
    }
    if done && !headers.has("content-length") {
        let length: usize = values.iter().map(Bytes::len).sum();
        headers.set("content-length", length.to_string());
    }
    outgoing.write_head(status, headers)?;
    let any = !values.is_empty();
    for value in values {
        outgoing.write(value);
    }
    if done {
        outgoing.end();
        return Ok(());
    }
    if !any && outgoing.writable() {
        outgoing.flush_headers();
    }
    write_from_reader(reader, outgoing, reading).await;
    Ok(())
}
/// `writeFromReadableStreamDefaultReader`: the rest of the body as it comes, until either end is closed.
async fn write_from_reader(reader: Reader, outgoing: &ServerResponse, mut reading: Option<Read>) {
    let reader = Rc::new(reader);
    let closed: Deferred<()> = Deferred::new();
    let cancel = {
        let (reader, closed) = (reader.clone(), closed.clone());
        Rc::new(move |error: Option<Error>| {
            reader.cancel(error).detach();
            closed.resolve(());
        })
    };
    let (on_close, on_error) = (cancel.clone(), cancel);
    let listening = [outgoing.on_close(move || on_close(None)), outgoing.on_error(move |e| on_error(Some(e.clone())))];
    loop {
        let read = reading.take().unwrap_or_else(|| reader.read());
        let chunk = match select(closed.promise(), read).await {
            Either::Left(_) => break,
            Either::Right((chunk, _)) => chunk,
        };
        match chunk {
            Ok(Some(chunk)) => {
                if !outgoing.write(chunk) {
                    let drained: Deferred<()> = Deferred::new();
                    let drain = drained.clone();
                    let waiting = outgoing.once_drain(move || {
                        drain.resolve(());
                    });
                    let left = matches!(select(closed.promise(), drained.promise()).await, Either::Left(_));
                    waiting.off();
                    if left {
                        break;
                    }
                }
            }
            Ok(None) => {
                outgoing.end();
                break;
            }
            Err(e) => {
                outgoing.destroy_with(e);
                break;
            }
        }
    }
    listening.iter().for_each(|l| l.off());
}
