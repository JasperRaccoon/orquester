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
use rt::ErrorClass;
use rt::abort::AbortSignal;
use rt::json::{Map, Value};
use rt::stream::Readable;
use std::borrow::Cow;
use ws::WebSocket;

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
        todo!()
    }

    /// `POST /v1/rpc`: the method's `result`, or a [`VphoneRpcError`] with vphoned's code.
    pub async fn call(&self, method: &str, params: Map<String, Value>, options: VphoneCallOptions) -> rt::Result<Map<String, Value>> {
        todo!()
    }

    /// `PUT /v1/files/content?path=…`: stream `body` into a guest file (written to a temporary file, renamed when complete).
    pub async fn put_file(&self, guest_path: &str, body: Readable, options: VphonePutFileOptions) -> rt::Result<()> {
        todo!()
    }

    /// A WebSocket on the API, with the bearer and no Origin.
    pub fn open_socket(&self, path: VphoneSocketPath) -> rt::Result<WebSocket> {
        todo!()
    }
}

/// The value when it is an object (not an array, not null).
pub fn as_record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}
