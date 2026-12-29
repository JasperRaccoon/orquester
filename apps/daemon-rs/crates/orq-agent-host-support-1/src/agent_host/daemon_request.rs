//! Port of apps/daemon/src/agent-host/daemon-request.ts
//!
//! One POST to the daemon's unix socket with the host's own bearer. It never fails for a daemon that is down, restarting or slow: each
//! way a call can end is a [`DaemonAnswer`].
use super::host_protocol::agent_host_auth_value;
use rt::abort::AbortSignal;
use rt::http::{self, AgentChoice, HttpHeaders, IncomingMessage, RequestOptions};
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Promise, buffer, json};
use serde::Serialize;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// How a call to the daemon ended.
#[derive(Clone, Debug, PartialEq)]
pub enum DaemonAnswer {
    /// The whole answer; `body` is its JSON, null when it is empty or does not read.
    Answer { status: u16, body: Value },
    TooLarge,
    CutOff,
    Timeout,
    Aborted,
    /// No daemon at the socket, or it went away before it answered.
    Unreachable { message: String },
}

/// What [`post_to_daemon`] sends. No `Debug`: the token must not reach a log.
pub struct DaemonRequest<'a, T> {
    pub socket_path: String,
    pub token: &'a str,
    /// One of [`daemon_routes_for_host`](super::host_protocol::daemon_routes_for_host).
    pub path: &'a str,
    pub payload: &'a T,
    /// The most of the answer read back.
    pub max_bytes: usize,
    /// `None`: no deadline.
    pub timeout_ms: Option<i64>,
    /// Aborting drops the connection; a call already aborted sends nothing.
    pub signal: Option<&'a AbortSignal>,
}

/// The first answer counts, and lets go of the clock and the signal.
#[derive(Default)]
struct Call {
    answer: Deferred<DaemonAnswer>,
    timer: RefCell<Option<Timer>>,
    listener: RefCell<Option<(AbortSignal, u64)>>,
}
impl Call {
    fn settle(&self, answer: DaemonAnswer) {
        if !self.answer.resolve(answer) {
            return;
        }
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        if let Some((signal, id)) = self.listener.take() {
            signal.off(id);
        }
    }
}

/// Sends the request now.
pub fn post_to_daemon<T: Serialize>(options: DaemonRequest<'_, T>) -> Promise<DaemonAnswer> {
    if options.signal.is_some_and(AbortSignal::aborted) {
        return Promise::resolved(DaemonAnswer::Aborted);
    }
    let payload = json::stringify(options.payload);
    let request = http::request(RequestOptions {
        socket_path: Some(options.socket_path),
        // No keep-alive pool: a socket pooled from a daemon that has since restarted would fail the next call for nothing.
        agent: AgentChoice::New,
        path: Some(options.path.to_owned()),
        method: Some("POST".to_owned()),
        headers: HttpHeaders::from([
            ("host", "daemon.localhost".to_owned()),
            ("authorization", agent_host_auth_value(options.token)),
            ("content-type", "application/json".to_owned()),
            ("content-length", payload.len().to_string()),
        ])
        .into(),
        ..Default::default()
    });
    let request = match request {
        Ok(request) => request,
        Err(error) => return Promise::resolved(DaemonAnswer::Unreachable { message: error.message().to_owned() }),
    };
    let call = Rc::new(Call::default());
    let (answered, max_bytes) = (call.clone(), options.max_bytes);
    request.on_response(move |response| read_answer(response, max_bytes, &answered));
    let give_up = |answer: DaemonAnswer| {
        let (call, request) = (call.clone(), request.clone());
        move || {
            call.settle(answer.clone());
            request.destroy();
        }
    };
    if let Some(signal) = options.signal {
        let on_abort = give_up(DaemonAnswer::Aborted);
        call.listener.replace(Some((signal.clone(), signal.on_abort(move |_| on_abort()))));
    }
    if let Some(timeout_ms) = options.timeout_ms {
        call.timer.replace(Some(set_timeout(timeout_ms, give_up(DaemonAnswer::Timeout)).unref()));
    }
    // ECONNREFUSED / ENOENT (no daemon), ECONNRESET / socket hang up (it died mid-call).
    let failed = call.clone();
    request.on_error(move |error| failed.settle(DaemonAnswer::Unreachable { message: error.message().to_owned() }));
    request.end_with(payload);
    call.answer.promise()
}

fn read_answer(response: &IncomingMessage, max_bytes: usize, call: &Rc<Call>) {
    let body: Rc<RefCell<Vec<u8>>> = Rc::default();
    let received = Cell::new(0);
    let (into, large, res) = (body.clone(), call.clone(), response.downgrade());
    response.on_data(move |chunk| {
        received.set(received.get() + chunk.len());
        if received.get() > max_bytes {
            large.settle(DaemonAnswer::TooLarge);
            if let Some(res) = res.upgrade() {
                res.destroy();
            }
            return;
        }
        into.borrow_mut().extend_from_slice(chunk);
    });
    let cut = call.clone();
    response.on_error(move |_| cut.settle(DaemonAnswer::CutOff));
    let (call, status) = (call.clone(), response.status_code());
    response.on_end(move || {
        let body = json::parse(&buffer::into_utf8(body.take())).unwrap_or(Value::Null);
        call.settle(DaemonAnswer::Answer { status, body });
    });
}
