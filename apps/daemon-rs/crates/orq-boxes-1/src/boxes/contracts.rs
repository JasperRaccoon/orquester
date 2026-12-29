//! Port of apps/daemon/src/boxes/contracts.ts
//!
//! Ephemeral AI VMs: the daemon-side seams between the box modules.
//! Every module under `boxes/` codes against these traits,
//! not against each other's structs, so they can be built
//! and tested independently (fakes in `boxes/testing.rs`).
//!
//! Conventions: a TS `() => void` unsubscribe is a [`Subscription`] (`off()`; dropping it keeps the listener). TS
//! overloads and generics that a trait object cannot carry are in the `…Ext` traits, implemented for every implementer
//! and for the `dyn` type: import them to call `connection.request(..)`, `process.on_exit(..)` and `hub.handle(..)`.
//! An implementer whose methods need a `this` that outlives the call keeps its own `Weak`.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BoxAgentCapability, BoxArch, BoxBoxToHostMethods, BoxChannelKind, BoxChannelSpec, BoxDetachSpec, BoxDetachedProcInfo, BoxExecSession, BoxForwardSpec,
    BoxHostToBoxMethods, BoxImageOffer, BoxKind, BoxLibc, BoxMethodName, BoxMethodParams, BoxMethodResult, BoxNic, BoxOs, BoxPathMap, BoxPriceSource,
    BoxProviderCredentialField, BoxProviderId, BoxPtySpec, BoxRegionOffer, BoxSizeOffer, BoxSummary, BoxSysInfo, BoxTarCompression, BoxTokenAgent,
};
use orq_config_3::config_pkg::StoredBox;
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::process::Signal;
use rt::stream::{Bytes, Duplex, Readable, Writable};
use rt::{Error, LocalBoxFuture, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::future::Future;
use std::rc::Rc;

/// TS `{ ok: true } | { ok: false; message: string }`: `Err` is the message of a check that said no, not a failure.
pub type OkOrMessage = std::result::Result<(), String>;

// The live link to one box (implemented by boxes/hub)

/// Options of a request to a box.
#[derive(Clone, Default)]
pub struct BoxRequestOptions {
    pub signal: Option<AbortSignal>,
    /// Default 30 s.
    pub timeout_ms: Option<i64>,
}

/// What [`BoxConnection::exec`] runs.
#[derive(Clone, Default)]
pub struct BoxExecOptions {
    pub command: String,
    pub args: Vec<String>,
    /// Box path (already mapped with `host_to_box_path`).
    pub cwd: Option<String>,
    pub env: Option<IndexMap<String, String>>,
    pub env_unset: Option<Vec<String>>,
    pub pty: Option<BoxPtySpec>,
    /// Survive disconnects; reattach with [`BoxConnection::attach`].
    pub detach: Option<BoxDetachSpec>,
    pub shell: Option<bool>,
    /// `desktop`: run in the interactive desktop session (Windows, `desktop-session` capability; else the open fails
    /// with `NO_DESKTOP_SESSION`).
    pub session: Option<BoxExecSession>,
    pub signal: Option<AbortSignal>,
}

/// How a [`BoxProcess`] ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxExit {
    pub code: Option<i64>,
    /// The name as the box sent it: a box of another OS may name one this host has no number for.
    pub signal: Option<String>,
}

/// The `EventEmitter` a [`BoxProcess`] is. A clone is the same emitter, so a stream callback can hold one without
/// holding the process.
#[derive(Clone, Default)]
pub struct BoxProcessEvents {
    pub spawn: Emitter<()>,
    pub exit: Emitter<BoxExit>,
    pub error: Emitter<Error>,
    pub detached: Emitter<()>,
}
impl BoxProcessEvents {
    /// An emitter without listeners.
    pub fn new() -> Self {
        Self::default()
    }
    /// `emit("spawn")`.
    pub fn emit_spawn(&self) {
        self.spawn.emit(&());
    }
    /// `emit("exit", code, signal)`.
    pub fn emit_exit(&self, code: Option<i64>, signal: Option<&str>) {
        self.exit.emit(&BoxExit { code, signal: signal.map(str::to_owned) });
    }
    /// `emit("error", error)`: uncaught when nobody listens.
    pub fn emit_error(&self, error: &Error) {
        if !self.error.emit(error) {
            rt::tick::uncaught(error);
        }
    }
    /// `emit("detached")`.
    pub fn emit_detached(&self) {
        self.detached.emit(&());
    }
}

/// A process running in the box, shaped like the parts of `ChildProcess` the daemon and agent host use (and like the
/// Agent SDK's `SpawnedProcess`). `exit_code`/`signal_code` are `None` while it runs. If the link drops and the process
/// was not detached, it ends with exit code `None` and signal `SIGHUP`. A detached process whose link drops emits
/// `detached` instead of `exit`. Listeners: [`BoxProcessExt`].
pub trait BoxProcess {
    fn stdin(&self) -> Writable;
    fn stdout(&self) -> Readable;
    fn stderr(&self) -> Readable;
    fn pid(&self) -> Option<i64>;
    fn proc_id(&self) -> Option<&str>;
    fn exit_code(&self) -> Option<i64>;
    /// The signal's name, as in [`BoxExit::signal`].
    fn signal_code(&self) -> Option<String>;
    fn killed(&self) -> bool;
    /// Detached processes: the output offset reached (stdout + stderr bytes, emission order), including any
    /// `droppedBytes` an attach reported: the `from_offset` for the next attach. After `spawn`, an attach whose offset is
    /// past the one asked for lost output.
    fn output_offset(&self) -> Option<i64> {
        None
    }
    /// Sends the signal (`None`: `SIGTERM`) to the process in the box. Returns false once it has exited.
    fn kill(&self, signal: Option<Signal>) -> bool;
    fn resize(&self, cols: i64, rows: i64);
    /// Its emitter.
    fn events(&self) -> &BoxProcessEvents;
}

/// `on`/`once` of a [`BoxProcess`]; `off` is the subscription's.
pub trait BoxProcessExt: BoxProcess {
    fn on_exit(&self, listener: impl Fn(Option<i64>, Option<&str>) + 'static) -> Subscription {
        self.events().exit.on(move |exit| listener(exit.code, exit.signal.as_deref()))
    }
    fn once_exit(&self, listener: impl Fn(Option<i64>, Option<&str>) + 'static) -> Subscription {
        self.events().exit.once(move |exit| listener(exit.code, exit.signal.as_deref()))
    }
    fn on_error(&self, listener: impl Fn(&Error) + 'static) -> Subscription {
        self.events().error.on(listener)
    }
    fn once_error(&self, listener: impl Fn(&Error) + 'static) -> Subscription {
        self.events().error.once(listener)
    }
    fn on_spawn(&self, listener: impl Fn() + 'static) -> Subscription {
        self.events().spawn.on(move |()| listener())
    }
    fn once_spawn(&self, listener: impl Fn() + 'static) -> Subscription {
        self.events().spawn.once(move |()| listener())
    }
    fn on_detached(&self, listener: impl Fn() + 'static) -> Subscription {
        self.events().detached.on(move |()| listener())
    }
    fn once_detached(&self, listener: impl Fn() + 'static) -> Subscription {
        self.events().detached.once(move |()| listener())
    }
}
impl<T: BoxProcess + ?Sized> BoxProcessExt for T {}

/// A host loopback port piped to a box port.
#[async_trait(?Send)]
pub trait BoxHostForward {
    /// Host loopback port that pipes to the box port.
    fn host_port(&self) -> u16;
    fn box_port(&self) -> u16;
    async fn close(&self) -> Result<()>;
}

/// Options of [`BoxConnection::forward_to_host`].
#[derive(Clone, Debug, Default)]
pub struct BoxForwardToHostOptions {
    /// The host port to listen on (absent: any free one).
    pub host_port: Option<u16>,
}

/// Options of [`BoxConnection::read_file`].
#[derive(Clone, Default)]
pub struct BoxReadFileOptions {
    pub offset: Option<i64>,
    pub length: Option<i64>,
    pub signal: Option<AbortSignal>,
}

/// Options of [`BoxConnection::write_file`].
#[derive(Clone, Debug, Default)]
pub struct BoxWriteFileOptions {
    pub mode: Option<i64>,
    pub mkdirs: Option<bool>,
}

/// Options of [`BoxConnection::read_tar`].
#[derive(Clone, Debug, Default)]
pub struct BoxReadTarOptions {
    pub exclude: Option<Vec<String>>,
}

/// Options of [`BoxConnection::write_tar`].
#[derive(Clone, Debug, Default)]
pub struct BoxWriteTarOptions {
    /// `gzip`: the stream is gzipped.
    pub compression: Option<BoxTarCompression>,
}

/// What [`BoxConnection::write_file`] writes (`Readable | Uint8Array | string`): pass `value.into()`.
#[derive(Clone)]
pub enum BoxFileData {
    Stream(Readable),
    Bytes(Bytes),
    Text(String),
}
impl From<Readable> for BoxFileData {
    fn from(stream: Readable) -> Self {
        BoxFileData::Stream(stream)
    }
}
impl From<Bytes> for BoxFileData {
    fn from(bytes: Bytes) -> Self {
        BoxFileData::Bytes(bytes)
    }
}
impl From<Vec<u8>> for BoxFileData {
    fn from(bytes: Vec<u8>) -> Self {
        BoxFileData::Bytes(bytes.into())
    }
}
impl From<&[u8]> for BoxFileData {
    fn from(bytes: &[u8]) -> Self {
        BoxFileData::Bytes(Bytes::copy_from_slice(bytes))
    }
}
impl From<String> for BoxFileData {
    fn from(text: String) -> Self {
        BoxFileData::Text(text)
    }
}
impl From<&str> for BoxFileData {
    fn from(text: &str) -> Self {
        BoxFileData::Text(text.to_owned())
    }
}

/// The link to one box. The object stays valid across reconnects. Typed requests: [`BoxConnectionExt::request`].
#[async_trait(?Send)]
pub trait BoxConnection {
    fn box_id(&self) -> &str;
    fn sys(&self) -> Rc<BoxSysInfo>;
    fn paths(&self) -> BoxPathMap;
    fn connected(&self) -> bool;
    fn agent_version(&self) -> String;
    /// Optional `orq-agent` features as of the latest hello; check before using one. Empty: none (an older `orq-agent`,
    /// or a connection that is not told, like a relay client's).
    fn capabilities(&self) -> Vec<BoxAgentCapability> {
        Vec::new()
    }
    /// With `ssh-server`: the built-in SSH server's host public key from the latest hello (`ssh-ed25519 AAAA…`).
    fn ssh_host_key(&self) -> Option<String> {
        None
    }
    /// The NICs `orq-agent` reported for Wake-on-LAN: the latest hello's, then each `sys.nics` event's
    /// (`BOX_NICS_EVENT`, applied before its `on_event` listeners run). `None`: not reported.
    fn nics(&self) -> Option<Vec<BoxNic>> {
        None
    }
    /// Detached processes as of the latest hello.
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo>;

    /// TS `request` with its types erased, for implementers and doubles; callers use [`BoxConnectionExt::request`].
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        self.request_raw(method, params, options).await
    }
    /// Untyped escape hatch for feature namespaces (`sync.*`, `tooling.*`, `mcp.*`).
    async fn request_raw(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value>;

    fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>>;
    fn attach(&self, proc_id: &str, from_offset: i64) -> Result<Rc<dyn BoxProcess>>;
    /// A TCP stream to `host:port` as seen from the box (default: loopback, 127.0.0.1 then ::1).
    async fn open_tcp(&self, port: u16, host: Option<&str>) -> Result<Duplex>;
    /// Listen on a host loopback port and pipe each connection to the box port (dev servers, OpenCode).
    async fn forward_to_host(&self, box_port: u16, options: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>>;
    /// Raw channel open for kinds without a helper.
    async fn open_channel(&self, spec: BoxChannelSpec) -> Result<Duplex>;

    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable>;
    /// Resolves once the box confirmed the atomic rename.
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()>;
    async fn read_tar(&self, path: &str, options: BoxReadTarOptions) -> Result<Readable>;
    /// Extract a tar stream into dir `path`.
    async fn write_tar(&self, path: &str, tar: Readable, options: BoxWriteTarOptions) -> Result<()>;

    /// `fs.change` and other box events.
    fn on_event(&self, name: &str, listener: Rc<dyn Fn(&Value)>) -> Subscription;
    /// Fires when the link drops or comes back.
    fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription;
}

/// Typed requests over a [`BoxConnection`].
pub trait BoxConnectionExt: BoxConnection {
    /// TS `request("fs.stat", params, options)`: `connection.request(box_methods::FsStat, params, options)`.
    fn request<K: BoxMethodName<BoxHostToBoxMethods>>(
        &self,
        _method: K,
        params: BoxMethodParams<BoxHostToBoxMethods, K>,
        options: BoxRequestOptions,
    ) -> impl Future<Output = Result<BoxMethodResult<BoxHostToBoxMethods, K>>> {
        async move { K::read_result(self.request_value(K::NAME, rt::json::to_value(&params), options).await?) }
    }
}
impl<T: BoxConnection + ?Sized> BoxConnectionExt for T {}

/// Context passed to handlers of box → host requests and channels.
#[derive(Clone, Debug)]
pub struct BoxRequestContext {
    pub box_id: String,
    pub record: Rc<StoredBox>,
}

/// Answers box → host method `K`.
pub type BoxRequestHandler<K> = Rc<
    dyn Fn(BoxRequestContext, BoxMethodParams<BoxBoxToHostMethods, K>, AbortSignal) -> LocalBoxFuture<'static, Result<BoxMethodResult<BoxBoxToHostMethods, K>>>,
>;

/// Answers a box → host method with its params as sent (`Value::Null` answers nothing).
pub type BoxRawRequestHandler = Rc<dyn Fn(BoxRequestContext, Value, AbortSignal) -> LocalBoxFuture<'static, Result<Value>>>;

/// Handles a box-opened channel (`host-tcp`, `ssh-agent`, `gh-api`, `mcp-bridge`). After an `Err` the hub logs it and
/// destroys the stream, as after a throw in TS.
pub type BoxChannelHandler = Rc<dyn Fn(BoxRequestContext, BoxChannelSpec, Duplex) -> Result<()>>;

/// One `forward.listen` sent by [`BoxHub::set_forwards`].
#[derive(Clone, Debug)]
pub struct BoxForwardOutcome {
    pub box_port: u16,
    /// `None`: the box listens on `box_port`.
    pub error: Option<Error>,
}

/// Options of [`BoxHub::wait_connected`].
#[derive(Clone, Default)]
pub struct BoxWaitConnectedOptions {
    pub signal: Option<AbortSignal>,
    pub timeout_ms: Option<i64>,
}

/// Options of [`BoxHub::set_forwards`].
#[derive(Clone, Copy, Debug, Default)]
pub struct BoxSetForwardsOptions {
    pub relisten: bool,
}

/// The daemon's side of every box link (implemented by boxes/hub). Typed handlers: [`BoxHubExt::handle`].
#[async_trait(?Send)]
pub trait BoxHub {
    /// The connection object for a box, whether or not it is connected right now. `None` = never connected.
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>>;
    /// Resolves when the box is connected (immediately if it is).
    async fn wait_connected(&self, box_id: &str, options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>>;
    /// Mint the single-use bootstrap token for a box; only its hash is stored (in the box record).
    async fn issue_bootstrap_token(&self, box_id: &str, ttl_ms: i64) -> Result<String>;
    /// Forget a box: close its link, refuse it from now on (used when it is destroyed).
    async fn revoke(&self, box_id: &str) -> Result<()>;
    /// The box's whole forward list (`forward.listen` ports in the box, piped to `host-tcp` targets), replacing the
    /// previous one; re-established on every connect (`welcome.config.forwards`). While the box is connected, removed
    /// ports are unlistened and new or changed ones listened on now: resolves once the box answered them all, with the
    /// outcome of each listen sent (`error` `None` = listening, else the box's error, e.g. code `EADDRINUSE`). A box not
    /// connected now gets the list at its next connect, and the call resolves with no outcomes. `relisten` sends a listen
    /// for every port of the list, unchanged ones too (one the box already listens on answers ok), so the outcomes say
    /// which of them the box listens on now (a welcome's listen that failed is not told).
    async fn set_forwards(&self, box_id: &str, forwards: Vec<BoxForwardSpec>, options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>>;
    /// Registers the handler of `method`, replacing the previous one, typed or raw.
    fn handle_raw(&self, method: &str, handler: BoxRawRequestHandler);
    /// Registers the handler of `kind`: `host-tcp`, `ssh-agent`, `gh-api` or `mcp-bridge`.
    fn handle_channel(&self, kind: BoxChannelKind, handler: BoxChannelHandler);
    /// `listener(box_id, connected)`.
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> Subscription;
}

/// Typed handler registration on a [`BoxHub`].
pub trait BoxHubExt: BoxHub {
    /// TS `handle("git.credential", handler)`: `hub.handle(box_methods::GitCredential, handler)`. Params that do not
    /// read as `K::Params` are answered with an error; TS hands them over unchecked, so a handler that reads or ignores
    /// odd params itself (a box is untrusted) registers with [`BoxHub::handle_raw`].
    fn handle<K: BoxMethodName<BoxBoxToHostMethods>>(&self, _method: K, handler: BoxRequestHandler<K>) {
        self.handle_raw(
            K::NAME,
            Rc::new(move |context, params, signal| {
                let handler = handler.clone();
                Box::pin(async move { Ok(rt::json::to_value(&handler(context, rt::json::from_value(params)?, signal).await?)) })
            }),
        );
    }
}
impl<T: BoxHub + ?Sized> BoxHubExt for T {}

// Providers (implemented under boxes/providers)

/// Credential field id → value, as stored in box-secrets.json.
pub type ProviderCredentials = IndexMap<String, String>;

/// What the new box must run first. The bootstrap module (boxes/bootstrap) builds it; each adapter delivers it the way
/// its provider allows (cloud-init user data, a startup script, a container start command, a workflow input).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxBootstrap {
    /// POSIX shell script (Linux/macOS). Downloads orq-agent from the daemon and starts it.
    pub posix_script: String,
    /// PowerShell script (Windows).
    pub powershell_script: String,
    /// For container providers: argv of the container's start command (runs `posix_script`).
    pub container_command: Vec<String>,
    /// For container providers that take env vars instead of a script body.
    pub env: IndexMap<String, String>,
    /// cloud-init user data wrapping `posix_script` (`#cloud-config` with a runcmd), for providers that want YAML.
    pub cloud_init: String,
    /// A compact first stage for providers that cap the script's size (vast.ai `onstart`): writes the secrets like
    /// `posix_script`, joins the tailnet, then fetches and runs the generic second stage (`boxRoutes.bootstrapScript`)
    /// with the bootstrap token. Test doubles may omit it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staged_posix_script: Option<String>,
}

rt::string_enum! {
    /// [`ProviderCreateRequest::prepare`].
    pub enum ProviderPrepare { None = "none", Devices = "devices" }
}

/// What [`BoxProviderAdapter::create`] makes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCreateRequest {
    pub box_id: String,
    /// `orq-<boxId>`: the instance name, and the reconciler's marker where tags are missing.
    pub name: String,
    pub kind: BoxKind,
    pub size: String,
    pub region: String,
    pub image: Option<String>,
    /// Applied as provider tags/labels where supported: always includes `orquester-box=<boxId>`.
    pub tags: IndexMap<String, String>,
    pub bootstrap: BoxBootstrap,
    /// Public key for providers that refuse to create Linux instances without one (it lands in the provider's default
    /// user, usually root); the matching private key is discarded, so no one logs in with it. Agents' SSH to a box
    /// (`boxes/agent-ssh/`) uses separate per-chat keys installed over the box's `BoxConnection` once it is ready, and
    /// is tunnelled through that connection too.
    pub ssh_public_key: String,
    /// Windows: an administrator password to set where the provider asks for one.
    pub windows_password: Option<String>,
    pub lifetime_minutes: Option<i64>,
    /// What the provider prepares before `orq-agent` starts, where it can (Blacksmith: `devices` restores the device
    /// caches for a device host). Absent: `none`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepare: Option<ProviderPrepare>,
}

rt::string_enum! {
    pub enum ProviderInstanceState { Pending = "pending", Running = "running", Stopped = "stopped", Gone = "gone", Error = "error" }
}

/// What a provider says about one instance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInstanceStatus {
    pub state: ProviderInstanceState,
    /// Provider wording, one line, for `stateReason` ("Destroyed in the Vultr dashboard").
    pub detail: Option<String>,
    pub public_ip: Option<String>,
    /// Live price if the provider reports one.
    pub hourly_usd: Option<f64>,
}

/// Provider-side identity of an instance (ids, zone, run id…), persisted as `StoredBox.provider_ref`.
pub type ProviderInstanceRef = Map<String, Value>;

/// What [`BoxProviderAdapter::create`] made.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCreateResult {
    #[serde(rename = "ref")]
    pub ref_: ProviderInstanceRef,
    pub hourly_usd: Option<f64>,
    /// Windows password the provider generated (stored in box-secrets.json, never returned).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_password: Option<String>,
    /// Hard deadline the provider imposes (macOS job timeout).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<String>,
}

/// An instance carrying Orquester's marker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderManagedInstance {
    #[serde(rename = "ref")]
    pub ref_: ProviderInstanceRef,
    pub name: String,
    /// From the `orquester-box` tag, or parsed from `orq-<boxId>`.
    pub box_id: Option<String>,
    pub created_at: Option<String>,
    pub state: ProviderInstanceState,
}

/// What a provider rents for one kind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderOffers {
    pub sizes: Vec<BoxSizeOffer>,
    pub regions: Vec<BoxRegionOffer>,
    pub images: Vec<BoxImageOffer>,
    pub price_source: BoxPriceSource,
}

/// Options of every provider call.
#[derive(Clone)]
pub struct ProviderCallOptions {
    pub signal: AbortSignal,
}

/// One provider.
#[async_trait(?Send)]
pub trait BoxProviderAdapter {
    fn id(&self) -> BoxProviderId;
    fn label(&self) -> &str;
    fn kinds(&self) -> &[BoxKind];
    fn website(&self) -> &str;
    fn credentials_url(&self) -> &str;
    fn credential_fields(&self) -> &[BoxProviderCredentialField];
    fn account_note(&self) -> Option<&str>;
    fn max_lifetime_minutes(&self) -> Option<i64>;

    /// A cheap authenticated read. Bad credentials are never a failure: they return `Ok(Err(message))`.
    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage>;
    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers>;
    /// Create the instance. Must not leave an unmarked instance behind: if the call fails after the provider accepted it,
    /// the instance still carries `name`/tags so the reconciler finds it.
    async fn create(&self, credentials: &ProviderCredentials, request: &ProviderCreateRequest, options: &ProviderCallOptions) -> Result<ProviderCreateResult>;
    async fn status(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<ProviderInstanceStatus>;
    /// Idempotent: an instance that is already gone resolves normally.
    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()>;
    /// Every instance carrying Orquester's marker (tag or `orq-` name prefix).
    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>>;
}

/// All adapters by id (boxes/providers/index.ts).
pub type BoxProviderRegistry = Rc<IndexMap<BoxProviderId, Rc<dyn BoxProviderAdapter>>>;

// Bootstrap, connectivity, OIDC (boxes/bootstrap, boxes/tailscale, boxes/github)

/// What a [`BuildBootstrap`] builds from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BootstrapInput {
    pub box_id: String,
    /// The origin `orq-agent` downloads itself from and dials (`https://…`).
    pub daemon_url: String,
    pub bootstrap_token: String,
    /// When the box joins the tailnet first: a single-use, ephemeral, tagged auth key.
    pub tailscale_auth_key: Option<String>,
    /// Container providers: run tailscaled in userspace-networking mode.
    pub container: bool,
}

/// Fails on an input that must not reach a script (a malformed box id, token or auth key).
pub type BuildBootstrap = Rc<dyn Fn(&BootstrapInput) -> Result<BoxBootstrap>>;

/// Options of [`TailscaleKeys::mint_auth_key`].
#[derive(Clone)]
pub struct TailscaleMintAuthKeyOptions {
    pub box_id: String,
    pub ttl_seconds: i64,
    pub signal: AbortSignal,
}

/// Options of [`TailscaleKeys::remove_node`].
#[derive(Clone)]
pub struct TailscaleRemoveNodeOptions {
    pub box_id: String,
    pub signal: AbortSignal,
}

/// The tailnet's side of a box.
#[async_trait(?Send)]
pub trait TailscaleKeys {
    /// A single-use, pre-authorized, ephemeral auth key tagged `tag:orq-box`, valid `ttl_seconds`.
    async fn mint_auth_key(&self, options: TailscaleMintAuthKeyOptions) -> Result<String>;
    /// Remove the box's node now (ephemeral nodes also expire on their own).
    async fn remove_node(&self, options: TailscaleRemoveNodeOptions) -> Result<()>;
}

/// Claims the daemon checks on a GitHub Actions OIDC token.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GithubOidcExpectation {
    /// `owner/name` of the control repo.
    pub repository: String,
    pub run_id: String,
    /// The daemon origin used as the token's audience.
    pub audience: String,
}

/// Options of a [`VerifyGithubOidc`].
#[derive(Clone)]
pub struct VerifyGithubOidcOptions {
    pub signal: AbortSignal,
    /// Epoch ms (default: the clock).
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// `(jwt, expectation, options)`; a token that does not check out is `Ok(Err(message))`.
pub type VerifyGithubOidc = Rc<dyn Fn(String, GithubOidcExpectation, VerifyGithubOidcOptions) -> LocalBoxFuture<'static, Result<OkOrMessage>>>;

// Box records and project locations (boxes/service)

/// Where a host path's project runs.
#[derive(Clone)]
pub enum ProjectLocation {
    Host,
    Box {
        box_id: String,
        record: Rc<StoredBox>,
        /// `None` until the box first connected.
        connection: Option<Rc<dyn BoxConnection>>,
    },
}

/// The box records. A record handed out is a snapshot: an update replaces it.
#[async_trait(?Send)]
pub trait BoxRegistry {
    fn list(&self) -> Vec<Rc<StoredBox>>;
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>>;
    fn summary(&self, box_id: &str) -> Option<BoxSummary>;
    /// The project box whose project path is `path` (or contains it). Host when none.
    fn locate(&self, path: &str) -> ProjectLocation;
    /// Like [`BoxRegistry::locate`] but fails with `BOX_NOT_READY` (409) unless the box is connected and ready; `None` on
    /// the host.
    async fn require_connected(&self, path: &str) -> Result<Option<Rc<dyn BoxConnection>>>;
    /// `listener(box_id)`.
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription;
}

// Agent tokens, config and transcript sync, tooling (boxes/broker, boxes/sync, boxes/tooling)

/// The agent CLIs whose tokens a box gets.
pub type BoxAgentId = BoxTokenAgent;

/// An access token handed out.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTokenGrant {
    pub access_token: String,
    /// Epoch ms; null when the provider gave none.
    pub expires_at: Option<i64>,
    /// Codex: `chatgptAccountId`; Grok: issuer/client keys the CLI needs. Never a refresh token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<IndexMap<String, String>>,
}

/// What [`AgentTokenBroker::get_token`] is asked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTokenRequest {
    pub box_id: String,
    pub agent: BoxAgentId,
    pub account_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_valid_seconds: Option<f64>,
    /// The token the CLI was refused with; renewed (holder rules apply) while it is still current.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected_access_token: Option<String>,
}

/// What [`AgentTokenBroker::get_lent_token`] is asked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LentTokenRequest {
    pub box_id: String,
    pub agent: BoxAgentId,
    pub account_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_valid_seconds: Option<f64>,
}

/// Hands out access tokens; never a refresh token; never a second refresher.
#[async_trait(?Send)]
pub trait AgentTokenBroker {
    async fn get_token(&self, request: AgentTokenRequest, signal: AbortSignal) -> Result<AgentTokenGrant>;
    /// For the host-side lend keeper only: never reachable from a box. An account lent to this box needs
    /// no session in it, and no token can be named as refused, so nothing on the box can force a renewal.
    async fn get_lent_token(&self, request: LentTokenRequest, signal: AbortSignal) -> Result<AgentTokenGrant>;
}

rt::string_enum! {
    /// TS `BoxAgentId | "opencode"`: the agent CLIs whose files are synced.
    pub enum BoxSyncAgent { Claude = "claude", Codex = "codex", Grok = "grok", Opencode = "opencode" }
}
impl From<BoxAgentId> for BoxSyncAgent {
    fn from(agent: BoxAgentId) -> Self {
        match agent {
            BoxAgentId::Claude => BoxSyncAgent::Claude,
            BoxAgentId::Codex => BoxSyncAgent::Codex,
            BoxAgentId::Grok => BoxSyncAgent::Grok,
        }
    }
}

/// What one agent CLI launch in a box needs synced first. All paths are host paths.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxSyncScope {
    pub agent: BoxSyncAgent,
    /// The account home (or a prepared profile dir) the CLI reads its config from.
    pub config_roots: Vec<String>,
    /// The chat whose turns may produce box → host changes (for approval cards).
    pub thread_id: Option<String>,
}

/// How far one config root's pass got.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxSyncProgress {
    /// A host path: one of the scope's roots, or a shared dir they link to.
    pub root: String,
    /// Files sent.
    pub done: i64,
    /// Files to send (0 while both sides are compared).
    pub total: i64,
}

/// Options of [`BoxConfigSync::ensure_synced`].
#[derive(Clone, Default)]
pub struct BoxEnsureSyncedOptions {
    /// Hears each root's pass as it goes (as often as files are sent: throttle before persisting).
    pub on_progress: Option<Rc<dyn Fn(BoxSyncProgress)>>,
}

/// Keeps agent config in step between host and box.
#[async_trait(?Send)]
pub trait BoxConfigSync {
    /// Bring the box's copy of `scope` up to date (hash compare) before a CLI starts.
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, signal: AbortSignal, options: BoxEnsureSyncedOptions) -> Result<()>;
    /// Keep pushing host changes to the box and collecting box changes for approval, until `off()`.
    fn watch(&self, box_id: &str, scope: &BoxSyncScope) -> Result<Subscription>;
    /// Mark the end of a turn: box changes collected since the last call become one approval set.
    async fn turn_ended(&self, box_id: &str, thread_id: &str) -> Result<()>;
    /// boxes (sync): mark the start of a turn, so box changes made while it runs wait for its `turn_ended` instead of being
    /// grouped by the idle debounce (with `thread_id: None`). Optional: without it every change is grouped by the debounce
    /// or by the next `turn_ended`.
    fn turn_started(&self, _box_id: &str, _thread_id: &str) -> Result<()> {
        Ok(())
    }
}

/// Whose session files a [`BoxTranscriptSync`] copies.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTranscriptRequest {
    pub agent: BoxSyncAgent,
    /// The config root the CLI ran with (host path): `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GROK_HOME`.
    pub config_root: String,
    /// The session's cwd (host path).
    pub cwd: String,
    /// The provider session id; `None` = a session whose id is not known yet (pull every changed file).
    pub session_ref: Option<String>,
}

/// Copies a session's provider files between host and box.
#[async_trait(?Send)]
pub trait BoxTranscriptSync {
    /// Before a CLI resumes in a box: push the session's provider files from the host.
    async fn push_for_resume(&self, box_id: &str, request: &BoxTranscriptRequest, signal: AbortSignal) -> Result<()>;
    /// After each turn: copy what the CLI appended back to the host at the same paths.
    async fn pull_after_turn(&self, box_id: &str, request: &BoxTranscriptRequest, signal: AbortSignal) -> Result<()>;
}

/// The target a session runs on, for plugins that contribute per-session tooling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolTarget {
    pub os: BoxOs,
    pub arch: BoxArch,
    pub libc: Option<BoxLibc>,
}

/// What tooling plugins add to a session's environment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolingContribution {
    /// Prepended to PATH (target path syntax).
    pub path_prepend: Vec<String>,
    pub env: IndexMap<String, String>,
    /// Files for Node's `--require`, appended to NODE_OPTIONS (target path syntax).
    pub node_require: Vec<String>,
}

/// Installs tooling plugins in boxes.
#[async_trait(?Send)]
pub trait BoxToolingProvisioner {
    /// Install every enabled tooling plugin for the box's target; idempotent.
    async fn provision(&self, box_id: &str, signal: AbortSignal) -> Result<()>;
    /// The env a session launched in the box gets from tooling plugins.
    fn contribution(&self, box_id: &str) -> SessionToolingContribution;
}
