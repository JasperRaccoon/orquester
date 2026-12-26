//! Port of apps/daemon/src/devices/hosts/vphone/guest-client.ts: a client of one VM's vphoned API (`Research/vphoned_http_api.md` in
//! vphone-cli), reached on this machine's loopback through the box link (`BoxConnection::forward_to_host` of the VM's `--api-listen
//! 127.0.0.1:<port>`).
//!
//! - Every request carries the launch's token as `Authorization: Bearer` (the host proxy admits a connection by its first request head and
//!   strips the header before vphoned sees it).
//! - Never an `Origin` header: vphoned refuses any request that has one (403), WebSocket upgrades too.
//! - `POST` bodies are `application/json` (else 415). vphoned closes each HTTP connection after one reply, so no agent keep-alive.
//! - Methods marked **force** in vphoned's catalog (uninstall, reboot, kill, …) are never sent: [`VphoneGuestClient::call`] refuses any
//!   params carrying `force`.
use bytes::Bytes;
use rt::abort::AbortSignal;
use rt::http::{self, AgentChoice, ClientRequest, HttpHeaders, RequestOptions};
use rt::json::{Map, Value};
use rt::stream::{Readable, pipeline};
use rt::time::{Timer, set_timeout};
use rt::url::UrlSearchParams;
use rt::{Deferred, Error, ErrorClass};
use serde_json::json;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use ws::{ClientOptions, PerMessageDeflate, WebSocket};

/// Where a VM's API answers on this machine, and its token (never logged, never in argv).
#[derive(Clone)]
pub struct VphoneGuestEndpoint {
    /// The loopback port that forwards to the VM's API.
    pub port: u16,
    pub token: String,
}

/// vphoned's refusal (its code), or `timeout`, `unreachable`, `too_large`, `refused`, `http_<status>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VphoneRpcError {
    pub code: String,
    pub message: String,
}
impl VphoneRpcError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}
impl ErrorClass for VphoneRpcError {
    fn name(&self) -> Cow<'static, str> {
        "VphoneRpcError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.clone())
    }
}

/// Options of a request to a VM.
#[derive(Clone, Default)]
pub struct VphoneCallOptions {
    pub signal: Option<AbortSignal>,
    /// Default 30 s.
    pub timeout_ms: Option<i64>,
}

/// Options of [`VphoneGuestClient::put_file`].
#[derive(Clone, Default)]
pub struct VphonePutFileOptions {
    pub signal: Option<AbortSignal>,
    /// Default 30 minutes.
    pub timeout_ms: Option<i64>,
    /// The file's mode, octal (`644`).
    pub mode: Option<String>,
}

rt::string_enum! {
    /// The API's WebSockets.
    pub enum VphoneSocketPath {
        Events = "/v1/events",
        HostScreen = "/v1/host/screen",
    }
}

const DEFAULT_TIMEOUT_MS: i64 = 30_000;
/// Answers larger than this are not vphoned's (a full-resolution screenshot is a few MiB).
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const JSON_TYPE: &str = "application/json";

thread_local! {
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

/// The client. Shared as `Rc<VphoneGuestClient>`; it holds no connection.
pub struct VphoneGuestClient {
    endpoint: VphoneGuestEndpoint,
}
impl VphoneGuestClient {
    pub fn new(endpoint: VphoneGuestEndpoint) -> Self {
        Self { endpoint }
    }

    /// `GET /v1/health`: resolves its JSON once vphoned answers 200.
    pub async fn health(&self, options: VphoneCallOptions) -> rt::Result<Map<String, Value>> {
        let response = self.http("GET", "/v1/health", None, options, JSON_TYPE).await?;
        if response.status != 200 {
            return Err(VphoneRpcError::new(format!("http_{}", response.status), format!("vphoned health answered {}", response.status)).into());
        }
        Ok(record_of(&response.body).unwrap_or_default())
    }

    /// `POST /v1/rpc`: the method's `result`, or a [`VphoneRpcError`] with vphoned's code.
    pub async fn call(&self, method: &str, params: Map<String, Value>, options: VphoneCallOptions) -> rt::Result<Map<String, Value>> {
        assert_safe_params(&params)?;
        let id = format!("orq-{}", NEXT_ID.replace(NEXT_ID.get() + 1));
        let request = rt::json::stringify(&json!({ "id": id, "method": method, "params": params }));
        let response = self.http("POST", "/v1/rpc", Some(GuestBody::Bytes(request)), options, JSON_TYPE).await?;
        let body = record_of(&response.body);
        if let Some(error) = body.as_ref().and_then(|body| as_record(body.get("error")?)) {
            let text = |key: &str| error.get(key).and_then(Value::as_str);
            return Err(VphoneRpcError::new(text("code").unwrap_or("error"), text("message").map_or_else(|| format!("{method} failed"), str::to_owned)).into());
        }
        match body {
            Some(body) if response.status == 200 => Ok(body.get("result").and_then(as_record).cloned().unwrap_or_default()),
            _ => Err(VphoneRpcError::new(format!("http_{}", response.status), format!("{method} answered {}", response.status)).into()),
        }
    }

    /// `PUT /v1/files/content?path=…`: stream `body` into a guest file (written to a temporary file, renamed when complete).
    pub async fn put_file(&self, guest_path: &str, body: Readable, options: VphonePutFileOptions) -> rt::Result<()> {
        let mut query = UrlSearchParams::from_pairs([("path", guest_path)]);
        if let Some(mode) = options.mode.filter(|mode| !mode.is_empty()) {
            query.append("mode", mode);
        }
        let call = VphoneCallOptions { signal: options.signal, timeout_ms: options.timeout_ms.or(Some(30 * 60_000)) };
        let path = format!("/v1/files/content?{query}");
        let response = self.http("PUT", &path, Some(GuestBody::Stream(body)), call, "application/octet-stream").await?;
        if !(200..300).contains(&response.status) {
            let body = record_of(&response.body);
            let error = body.as_ref().and_then(|body| as_record(body.get("error")?));
            let text = |key: &str| error.and_then(|error| error.get(key)?.as_str()).map(str::to_owned);
            let code = text("code").unwrap_or_else(|| format!("http_{}", response.status));
            return Err(VphoneRpcError::new(code, text("message").unwrap_or_else(|| format!("Upload answered {}", response.status))).into());
        }
        Ok(())
    }

    /// A WebSocket on the API, with the bearer and no Origin.
    pub fn open_socket(&self, path: VphoneSocketPath) -> rt::Result<WebSocket> {
        WebSocket::new(
            &format!("ws://127.0.0.1:{}{path}", self.endpoint.port),
            ClientOptions {
                headers: HttpHeaders::from([("authorization", format!("Bearer {}", self.endpoint.token))]).into(),
                per_message_deflate: PerMessageDeflate::Off,
                max_payload: Some(MAX_RESPONSE_BYTES as i64),
                ..Default::default()
            },
        )
    }

    async fn http(&self, method: &'static str, path: &str, body: Option<GuestBody>, options: VphoneCallOptions, content_type: &str) -> rt::Result<GuestAnswer> {
        if options.signal.as_ref().is_some_and(AbortSignal::aborted) {
            return Err(abort_error());
        }
        let mut headers = HttpHeaders::from([("authorization", format!("Bearer {}", self.endpoint.token)), ("connection", "close".to_owned())]);
        if body.is_some() {
            headers.set("content-type", content_type);
        }
        if let Some(GuestBody::Bytes(text)) = &body {
            headers.set("content-length", text.len().to_string());
        }
        let req = http::request(RequestOptions {
            host: Some("127.0.0.1".to_owned()),
            port: Some(self.endpoint.port),
            method: Some(method.to_owned()),
            path: Some(path.to_owned()),
            headers: headers.into(),
            agent: AgentChoice::New,
            ..Default::default()
        })?;
        let call = Rc::new(GuestCall { req: RefCell::new(Some(req.clone())), done: Deferred::new(), timer: RefCell::default(), abort: RefCell::default() });
        let late = call.clone();
        let in_time = format!("vphoned did not answer {method} {} in time", path.split('?').next().unwrap_or_default());
        let timer = set_timeout(options.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS), move || late.finish(Err(VphoneRpcError::new("timeout", in_time).into())));
        call.timer.replace(Some(timer));
        if let Some(signal) = options.signal {
            let this = call.clone();
            let id = signal.on_abort(move |_| this.finish(Err(abort_error())));
            call.abort.replace(Some((signal, id)));
        }
        let this = call.clone();
        req.on_error(move |error| this.finish(Err(VphoneRpcError::new("unreachable", format!("vphoned is not reachable ({})", error.message())).into())));
        let this = call.clone();
        req.on_response(move |response| {
            let chunks = Rc::new(RefCell::new(Vec::<u8>::new()));
            let size = Cell::new(0);
            let (call, into) = (this.clone(), chunks.clone());
            response.on_data(move |chunk| {
                size.set(size.get() + chunk.len());
                if size.get() > MAX_RESPONSE_BYTES {
                    call.finish(Err(VphoneRpcError::new("too_large", "vphoned's answer is too large").into()));
                    return;
                }
                into.borrow_mut().extend_from_slice(chunk);
            });
            let (call, status) = (this.clone(), response.status_code());
            response.on_end(move || call.finish(Ok(GuestAnswer { status, body: chunks.take().into() })));
            let call = this.clone();
            response.on_error(move |error| call.finish(Err(VphoneRpcError::new("unreachable", error.message()).into())));
        });
        match body {
            None => req.end(),
            Some(GuestBody::Bytes(text)) => req.end_with(text),
            Some(GuestBody::Stream(body)) => {
                let (this, sent) = (call.clone(), pipeline(&[&body, &req]));
                rt::spawn(async move {
                    if let Err(error) = sent.await {
                        this.finish(Err(error));
                    }
                })
                .detach();
            }
        }
        drop(req);
        call.done.promise().await
    }
}

/// A request's body.
enum GuestBody {
    Bytes(String),
    Stream(Readable),
}

#[derive(Clone)]
struct GuestAnswer {
    status: u16,
    body: Bytes,
}

/// One request in flight. The request is let go once it is settled, so that its listeners keep nothing alive.
struct GuestCall {
    req: RefCell<Option<ClientRequest>>,
    done: Deferred<rt::Result<GuestAnswer>>,
    timer: RefCell<Option<Timer>>,
    abort: RefCell<Option<(AbortSignal, u64)>>,
}
impl GuestCall {
    fn finish(&self, answer: rt::Result<GuestAnswer>) {
        if self.done.is_settled() {
            return;
        }
        let failed = answer.is_err();
        self.done.resolve(answer);
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        if let Some((signal, id)) = self.abort.take() {
            signal.off(id);
        }
        if let Some(req) = self.req.take()
            && failed
        {
            req.destroy();
        }
    }
}

/// Refuse anything that would confirm a **force** method.
fn assert_safe_params(params: &Map<String, Value>) -> rt::Result<()> {
    if params.contains_key("force") {
        return Err(VphoneRpcError::new("refused", "Orquester never sends vphoned's force methods.").into());
    }
    Ok(())
}

fn abort_error() -> Error {
    Error::named("AbortError", "The request was cancelled.")
}

/// The JSON object in a body; `None` for anything else.
fn record_of(body: &[u8]) -> Option<Map<String, Value>> {
    match rt::json::parse_bytes(body) {
        Ok(Value::Object(record)) => Some(record),
        _ => None,
    }
}

/// The value when it is an object (not an array, not null).
pub fn as_record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}
