//! Port of apps/daemon/src/boxes/hub/hub.ts
//!
//! The daemon's side of every box link ([`BoxHub`], contracts.rs): accepts the connect WebSocket, authenticates the box's `hello`, runs
//! the version handshake, and keeps one [`BoxConnection`] per box valid across reconnects. Box → host requests and box-opened channels
//! go to the registered handlers. Each box that has connected gets a local relay socket for the agent host.
//!
//! Never logs a control frame's params, env or results, nor any token.
use super::auth::{box_id_of_secret, hash_secret, mint_box_secret, secret_matches, unverified_jwt_audience};
use super::builds::BoxAgentBuilds;
use super::relay::BoxRelayServer;
use crate::boxes::github::oidc::{github_oidc_audience, parse_github_oidc_authorization};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BOX_HEARTBEAT_MS, BOX_PROTOCOL_VERSION, BoxAgentConfig, BoxAuth, BoxChannelKind, BoxChannelSpec, BoxControlMessage, BoxForwardSpec, BoxGhConfig, BoxHello,
    BoxReject, BoxRejectCode, BoxWelcome, box_agent_platform, box_path_map_for, box_routes, parse_box_nics, parse_control_message,
};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxForwardOutcome, BoxHub, BoxRawRequestHandler, BoxRequestContext, BoxSetForwardsOptions, BoxWaitConnectedOptions,
    GithubOidcExpectation, VerifyGithubOidc, VerifyGithubOidcOptions,
};
use orq_boxes_client_1::boxes::client::connection::{
    DEFAULT_REQUEST_TIMEOUT_MS, LinkInfo, LinkedBoxConnection, LinkedBoxConnectionOptions, OnWatchLost, channel_duplex,
};
use orq_boxes_client_1::boxes::client::mux::{BoxError, BoxMux, MuxChannelStarter, MuxHandlers, MuxRequestOptions, MuxTransport};
use orq_config_3::config_pkg::{StoredBox, box_socket_path};
use orq_root_4::boxes::service::store::BoxRecordMutation;
use rt::abort::AbortSignal;
use rt::console::Logged;
use rt::events::{Emitter, Subscription};
use rt::http::{HeaderValue, HttpHeaders};
use rt::stream::Bytes;
use rt::time::{Timer, set_interval, set_timeout};
use rt::{Deferred, Error, LocalBoxFuture, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use ws::WebSocket;

/// Box records as the hub needs them (implemented by boxes/service over boxes.json). `service/store.ts` has a trait of the same name
/// whose `update` answers `None` for a box that is gone.
#[async_trait(?Send)]
pub trait BoxRecordStore {
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>>;
    /// Apply `mutate` to the stored record and persist it; fails when the record is gone or `mutate` does.
    async fn update(&self, box_id: &str, mutate: BoxRecordMutation) -> Result<Rc<StoredBox>>;
}

/// The hub's logger: a message and an object of fields (empty: none), which a console logger prints with `inspect_fields`.
pub trait BoxHubLogger {
    fn info(&self, message: &str, fields: &[(&str, Logged<'_>)]);
    fn warn(&self, message: &str, fields: &[(&str, Logged<'_>)]);
}

/// The `gh` login the host brokers for a box.
pub type BoxGhLogin = Rc<dyn Fn(BoxRequestContext) -> LocalBoxFuture<'static, Result<Option<BoxGhConfig>>>>;

/// What [`create_box_hub`] is built from.
#[derive(Clone)]
pub struct BoxHubDeps {
    pub appdir: String,
    pub records: Rc<dyn BoxRecordStore>,
    pub verify_github_oidc: VerifyGithubOidc,
    /// The daemon URLs boxes dial (public URL, tailnet URL); their origins are the accepted OIDC audiences.
    pub daemon_urls: Rc<dyn Fn() -> Vec<String>>,
    /// Source of `orq-agent` builds for the version handshake; `None` skips the handshake.
    pub builds: Option<Rc<dyn BoxAgentBuilds>>,
    /// False refuses every box with BOXES_DISABLED (plugin off). Default: enabled.
    pub enabled: Option<Rc<dyn Fn() -> bool>>,
    /// Epoch ms (default: the clock).
    pub now: Option<Rc<dyn Fn() -> i64>>,
    pub logger: Option<Rc<dyn BoxHubLogger>>,
    /// Heartbeat interval sent in `welcome` and used for the daemon's own pings.
    pub heartbeat_ms: Option<i64>,
    /// Per-box relay sockets (default true).
    pub relay: Option<bool>,
    /// The `gh` login of `welcome.config.gh`, asked at every connect; answering or being `None` = none.
    pub gh_login: Option<BoxGhLogin>,
}
impl BoxHubDeps {
    /// The required ones, with every optional one at its default.
    pub fn new(appdir: impl Into<String>, records: Rc<dyn BoxRecordStore>, verify_github_oidc: VerifyGithubOidc, daemon_urls: Rc<dyn Fn() -> Vec<String>>) -> Self {
        Self {
            appdir: appdir.into(),
            records,
            verify_github_oidc,
            daemon_urls,
            builds: None,
            enabled: None,
            now: None,
            logger: None,
            heartbeat_ms: None,
            relay: None,
            gh_login: None,
        }
    }
}

/// The hub plus what the routes need. An `Rc` of it is also an `Rc<dyn BoxHub>`.
#[async_trait(?Send)]
pub trait BoxHubServer: BoxHub {
    /// Serve one connect WebSocket (listeners are attached synchronously).
    fn accept_web_socket(&self, socket: WebSocket);
    /// Box auth for the agent-binary route: `Bearer <bootstrap|credential>` or `GitHubOIDC <jwt>` + `X-Orq-Box-Id`. The id of the box
    /// (TS `{ boxId }`), or `None` when it is not one.
    async fn authorize_download(&self, headers: &HttpHeaders) -> Option<String>;
    fn builds(&self) -> Option<Rc<dyn BoxAgentBuilds>>;
    /// Drop every live link (the plugin was turned off). The boxes keep running and keep redialling; `enabled` decides whether they are
    /// let back in (else their hello gets `BOXES_DISABLED`).
    fn disconnect_all(&self, reason: &str);
    /// Close every link and relay; later connects are refused.
    async fn close(&self);
}

const HELLO_TIMEOUT_MS: i64 = 30_000;
/// Largest WebSocket message a box may send before its hello is authenticated (a hello is a few KiB): an unauthenticated peer cannot
/// make the daemon buffer the ws default of 100 MiB per message.
pub const BOX_PRE_AUTH_MAX_MESSAGE_BYTES: i64 = 64 * 1024;
/// Largest message on an authenticated link: data frames are at most `BOX_MAX_FRAME_PAYLOAD` + 5 bytes; control frames (a large
/// `fs.readdir` answer) get what orq-agent itself accepts from the daemon.
pub const BOX_LINK_MAX_MESSAGE_BYTES: i64 = 64 * 1024 * 1024;
/// Frames a box may send after its hello and before the welcome (orq-agent sends none).
const EARLY_MAX_BYTES: usize = 64 * 1024;
const OIDC_TIMEOUT_MS: i64 = 30_000;
const UPDATE_TIMEOUT_MS: i64 = 5 * 60_000;
// WebSocket close codes the hub uses.
const CLOSE_REPLACED: u16 = 4000;
const CLOSE_REVOKED: u16 = 4001;
const CLOSE_PROTOCOL: u16 = 1002;
const CLOSE_POLICY: u16 = 1008;
const CLOSE_HEARTBEAT: u16 = 4002;

/// A box that proved who it is.
struct Authenticated {
    box_id: String,
    record: Rc<StoredBox>,
    /// Minted for this connect (the bootstrap token was used).
    credential: Option<String>,
}
struct AuthRefusal {
    code: BoxRejectCode,
    message: String,
}
/// `Err` is an answer, not a failure.
type AuthResult = std::result::Result<Authenticated, AuthRefusal>;

fn refuse(code: BoxRejectCode, message: impl Into<String>) -> AuthResult {
    Err(AuthRefusal { code, message: message.into() })
}
fn auth_failed(message: impl Into<String>) -> AuthResult {
    refuse(BoxRejectCode::AuthFailed, message)
}
fn box_destroyed() -> AuthResult {
    refuse(BoxRejectCode::BoxDestroyed, "This box was destroyed")
}

/// `auth?.kind` for a log line.
fn logged_kind(auth: &BoxAuth) -> Logged<'static> {
    Logged::or_undefined(auth.kind().map(str::to_owned))
}

/// Epoch ms of a bootstrap token's expiry, if it has one that reads.
fn bootstrap_expiry(record: &StoredBox) -> Option<i64> {
    rt::json::non_empty(record.bootstrap_expires_at.as_deref()).and_then(rt::date::parse_ms)
}

struct LiveLink {
    socket: WebSocket,
    mux: Rc<BoxMux>,
    heartbeat: Timer,
}

/// What a connect socket's messages go to: nothing until its box is linked.
type Feed = Rc<RefCell<Option<Rc<dyn Fn(Bytes, bool)>>>>;
/// Frames that arrive while the hello is being authenticated, and whether each is binary.
type EarlyFrames = Rc<RefCell<Vec<(Bytes, bool)>>>;

/// The box's end of a mux: its WebSocket while it is open.
struct SocketTransport(WebSocket);
impl MuxTransport for SocketTransport {
    fn send_text(&self, text: String) {
        if self.0.is_open() {
            let _ = self.0.send(text);
        }
    }
    fn send_binary(&self, frame: Vec<u8>) {
        if self.0.is_open() {
            let _ = self.0.send(frame);
        }
    }
}

struct Hub {
    /// Itself, for what outlives a `&self` call (socket listeners, timers, mux handlers).
    this: Weak<Hub>,
    deps: BoxHubDeps,
    heartbeat_ms: i64,
    connections: RefCell<IndexMap<String, Rc<LinkedBoxConnection>>>,
    links: RefCell<IndexMap<String, Rc<LiveLink>>>,
    relays: RefCell<IndexMap<String, Rc<BoxRelayServer>>>,
    /// A list is compared by identity: one set during the version handshake is sent after it.
    forwards: RefCell<IndexMap<String, Rc<Vec<BoxForwardSpec>>>>,
    revoked: RefCell<IndexSet<String>>,
    request_handlers: RefCell<IndexMap<String, BoxRawRequestHandler>>,
    channel_handlers: RefCell<IndexMap<BoxChannelKind, BoxChannelHandler>>,
    /// `(box id, connected)`.
    changes: Emitter<(String, bool)>,
    closed: Cell<bool>,
}

fn reject(socket: &WebSocket, code: BoxRejectCode, message: &str, upgrade_url: Option<String>) {
    let frame = BoxControlMessage::Reject(BoxReject { code, message: message.to_owned(), upgrade_url });
    if socket.send(rt::json::stringify(&frame)).and_then(|()| socket.close_with(CLOSE_POLICY, code.as_str())).is_err() {
        socket.terminate();
    }
}

impl Hub {
    fn info(&self, message: &str, fields: &[(&str, Logged<'_>)]) {
        if let Some(logger) = &self.deps.logger {
            logger.info(message, fields);
        }
    }
    fn warn(&self, message: &str, fields: &[(&str, Logged<'_>)]) {
        if let Some(logger) = &self.deps.logger {
            logger.warn(message, fields);
        }
    }
    fn now(&self) -> i64 {
        self.deps.now.as_ref().map_or_else(rt::time::now_ms, |now| now())
    }
    fn clock(&self) -> Rc<dyn Fn() -> i64> {
        self.deps.now.clone().unwrap_or_else(|| Rc::new(rt::time::now_ms))
    }
    fn is_revoked(&self, box_id: &str) -> bool {
        self.revoked.borrow().contains(box_id)
    }
    /// Refused from now on: destroyed, or about to be.
    fn is_gone(&self, box_id: &str, record: &StoredBox) -> bool {
        record.state == "destroyed" || self.is_revoked(box_id)
    }
    fn link(&self, box_id: &str) -> Option<Rc<LiveLink>> {
        self.links.borrow().get(box_id).cloned()
    }
    fn is_linked(&self, box_id: &str, link: &Rc<LiveLink>) -> bool {
        self.links.borrow().get(box_id).is_some_and(|current| Rc::ptr_eq(current, link))
    }
    fn connection(&self, box_id: &str) -> Option<Rc<LinkedBoxConnection>> {
        self.connections.borrow().get(box_id).cloned()
    }
    fn forward_list(&self, box_id: &str) -> Option<Rc<Vec<BoxForwardSpec>>> {
        self.forwards.borrow().get(box_id).cloned()
    }

    fn context(&self, box_id: &str) -> Result<BoxRequestContext> {
        let Some(record) = self.deps.records.get(box_id) else { return Err(BoxError::new("BOX_UNKNOWN", "The box record is gone").into()) };
        Ok(BoxRequestContext { box_id: box_id.to_owned(), record })
    }

    fn audiences(&self) -> IndexSet<String> {
        // A malformed configured URL is not an audience.
        (self.deps.daemon_urls)().iter().filter_map(|url| github_oidc_audience(url).ok()).collect()
    }

    async fn verify_oidc(&self, box_id: &str, jwt: &str) -> Result<AuthResult> {
        let Some(record) = self.deps.records.get(box_id) else { return Ok(auth_failed("Unknown box")) };
        if self.is_gone(box_id, &record) {
            return Ok(box_destroyed());
        }
        let field = |key: &str| record.provider_ref.as_ref().and_then(|provider_ref| provider_ref.get(key));
        let repository = rt::json::non_empty(field("repository").and_then(Value::as_str)).map(str::to_owned);
        let run_id = field("runId").filter(|run_id| !run_id.is_null()).map(rt::json::string).filter(|run_id| !run_id.is_empty());
        let (Some(repository), Some(run_id)) = (repository, run_id) else {
            return Ok(auth_failed("This box has no GitHub dispatch to check against"));
        };
        let claimed = unverified_jwt_audience(jwt).unwrap_or_default();
        let Some(audience) = self.audiences().into_iter().find(|candidate| claimed.contains(candidate)) else {
            return Ok(auth_failed("The OIDC token is for another audience"));
        };
        let options = VerifyGithubOidcOptions { signal: AbortSignal::timeout(OIDC_TIMEOUT_MS), now: Some(self.clock()) };
        let verdict = (self.deps.verify_github_oidc)(jwt.to_owned(), GithubOidcExpectation { repository, run_id, audience }, options).await?;
        Ok(match verdict {
            Err(message) => auth_failed(format!("GitHub OIDC: {message}")),
            Ok(()) => Ok(Authenticated { box_id: box_id.to_owned(), record, credential: None }),
        })
    }

    async fn authenticate(&self, auth: &BoxAuth) -> AuthResult {
        match auth {
            BoxAuth::Bootstrap { token } => {
                let known = box_id_of_secret(token).and_then(|box_id| Some((self.deps.records.get(&box_id)?, box_id)));
                let Some((record, box_id)) = known else { return auth_failed("Unknown bootstrap token") };
                if self.is_gone(&box_id, &record) {
                    return box_destroyed();
                }
                let expected = record.bootstrap_token_hash.clone();
                if !secret_matches(token, expected.as_deref()) {
                    return auth_failed("Invalid or already used bootstrap token");
                }
                if bootstrap_expiry(&record).is_none_or(|expires| expires <= self.now()) {
                    return auth_failed("The bootstrap token expired");
                }
                let credential = mint_box_secret(&box_id);
                let credential_hash = hash_secret(&credential);
                // Single use: consume it in the same write that stores the credential.
                let consume: BoxRecordMutation = Box::new(move |record| {
                    if record.bootstrap_token_hash != expected {
                        return Err(BoxError::new("AUTH_FAILED", "The bootstrap token was used concurrently").into());
                    }
                    record.credential_hash = Some(credential_hash);
                    record.bootstrap_token_hash = None;
                    record.bootstrap_expires_at = None;
                    Ok(())
                });
                match self.deps.records.update(&box_id, consume).await {
                    Ok(record) => Ok(Authenticated { box_id, record, credential: Some(credential) }),
                    Err(_) => auth_failed("Invalid or already used bootstrap token"),
                }
            }
            BoxAuth::Credential { box_id, credential } => {
                let record = if box_id.is_empty() { None } else { self.deps.records.get(box_id) };
                let Some(record) = record.filter(|_| box_id_of_secret(credential).as_ref() == Some(box_id)) else {
                    return auth_failed("Invalid box credential");
                };
                if self.is_gone(box_id, &record) {
                    return box_destroyed();
                }
                if !secret_matches(credential, record.credential_hash.as_deref()) {
                    return auth_failed("Invalid box credential");
                }
                Ok(Authenticated { box_id: box_id.clone(), record, credential: None })
            }
            BoxAuth::GithubOidc { box_id, jwt } => {
                if box_id.is_empty() || jwt.is_empty() {
                    return auth_failed("Missing OIDC token");
                }
                match self.verify_oidc(box_id, jwt).await {
                    Ok(result) => result,
                    Err(error) => auth_failed(format!("GitHub OIDC check failed: {}", error.message())),
                }
            }
            BoxAuth::Other(_) => auth_failed("Unknown authentication kind"),
        }
    }

    async fn ensure_relay(&self, box_id: &str, connection: &Rc<LinkedBoxConnection>) {
        if !self.deps.relay.unwrap_or(true) || self.relays.borrow().contains_key(box_id) || self.closed.get() {
            return;
        }
        let relay = BoxRelayServer::new(box_id, connection.clone(), &box_socket_path(&self.deps.appdir, box_id), self.deps.logger.clone());
        self.relays.borrow_mut().insert(box_id.to_owned(), relay.clone());
        if let Err(error) = relay.start().await {
            self.relays.borrow_mut().shift_remove(box_id);
            self.warn("box relay socket could not start", &[("boxId", box_id.into()), ("error", error.message().into())]);
        }
    }

    /// Changes a box's record without waiting for it.
    fn touch_record(&self, box_id: &str, hello: Option<&BoxHello>) {
        let Some(this) = self.this.upgrade() else { return };
        let (box_id, clock, sys) = (box_id.to_owned(), self.clock(), hello.map(|hello| hello.sys.clone()));
        let touch: BoxRecordMutation = Box::new(move |record| {
            record.last_seen_at = Some(Some(rt::date::iso(clock())));
            if let Some(sys) = sys {
                record.os = Some(Some(sys.os.to_string()));
                record.arch = Some(Some(sys.arch.to_string()));
                record.libc = Some(sys.libc.map(|libc| libc.to_string()));
            }
            Ok(())
        });
        rt::spawn(async move {
            if let Err(error) = this.deps.records.update(&box_id, touch).await {
                this.warn("could not update the box record", &[("boxId", box_id.as_str().into()), ("error", error.message().into())]);
            }
        })
        .detach();
    }

    async fn serve_box_request(&self, box_id: &str, method: &str, params: Value, signal: AbortSignal) -> Result<Value> {
        let handler = self.request_handlers.borrow().get(method).cloned();
        let Some(handler) = handler else { return Err(BoxError::new("UNKNOWN_METHOD", format!("Unknown method {method}")).into()) };
        handler(self.context(box_id)?, params, signal).await
    }

    fn serve_box_channel(self: &Rc<Self>, box_id: &str, spec: &BoxChannelSpec) -> Option<MuxChannelStarter> {
        let handler = self.channel_handlers.borrow().get(&spec.kind()?).cloned()?;
        let context = self.context(box_id).ok()?;
        let (this, spec) = (self.clone(), spec.clone());
        Some(Box::new(move |channel| {
            let stream = channel_duplex(&channel);
            let kind = Logged::or_undefined(spec.kind_str().map(str::to_owned));
            let box_id = context.box_id.clone();
            if let Err(error) = handler(context, spec, stream.clone()) {
                this.warn("box channel handler failed", &[("boxId", box_id.into()), ("kind", kind), ("error", error.message().into())]);
                stream.destroy();
            }
        }))
    }

    fn drop_link(&self, box_id: &str, link: &Rc<LiveLink>) {
        link.heartbeat.clear();
        if self.is_linked(box_id, link) {
            self.links.borrow_mut().shift_remove(box_id);
            if let Some(connection) = self.connection(box_id)
                && connection.current_link_is(&link.mux)
            {
                connection.detach_link(Some(&link.mux));
                self.changes.emit(&(box_id.to_owned(), false));
            }
            self.touch_record(box_id, None);
        }
        // Only now fail the link's channels: everyone (the relay's clients too) already knows the box is away, so a detached process's
        // viewer that loses its channel waits for the reconnect instead of reattaching into a link that is not there.
        link.mux.shutdown();
    }

    /// Unlisten what `previous` had and `next` has not, then listen the new or changed ports (all of `next` with `relisten`).
    async fn send_forward_changes(
        self: Rc<Self>,
        box_id: String,
        mux: Rc<BoxMux>,
        previous: Vec<BoxForwardSpec>,
        next: Vec<BoxForwardSpec>,
        relisten: bool,
    ) -> Vec<BoxForwardOutcome> {
        let options = MuxRequestOptions { timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS, signal: None };
        // Unlistened first: a new forward may take a port just given up.
        let given_up = previous.iter().filter(|old| !next.iter().any(|forward| forward.box_port == old.box_port));
        let unlistened: Vec<_> = given_up.map(|old| mux.request("forward.unlisten", json!({ "boxPort": old.box_port }), options.clone())).collect();
        rt::promise::all_settled(unlistened).await;
        let is_changed = |spec: &BoxForwardSpec| previous.iter().find(|old| old.box_port == spec.box_port).is_none_or(|old| old.target != spec.target);
        let listened = next.into_iter().filter(|spec| relisten || is_changed(spec)).map(|spec| {
            let (this, mux, box_id, options) = (self.clone(), mux.clone(), box_id.clone(), options.clone());
            async move {
                let error = mux.request("forward.listen", rt::json::to_value(&spec), options).await.err();
                if let Some(error) = &error {
                    let fields = [("boxId", box_id.into()), ("boxPort", spec.box_port.into()), ("error", error.message().into())];
                    this.warn("forward.listen failed", &fields);
                }
                BoxForwardOutcome { box_port: spec.box_port, error }
            }
        });
        rt::promise::all_settled(listened).await
    }

    /// Version handshake: ask an outdated agent to update; true = keep serving this link.
    async fn handshake_version(&self, box_id: &str, hello: &BoxHello, mux: &Rc<BoxMux>, socket: &WebSocket) -> bool {
        let Some(builds) = &self.deps.builds else { return true };
        let current = match builds.current().await {
            Ok(current) => current,
            Err(error) => {
                self.warn("orq-agent builds unavailable", &[("error", error.message().into())]);
                None
            }
        };
        if current.is_none_or(|version| version == hello.agent_version) {
            return true;
        }
        let platform = box_agent_platform(hello.sys.os, hello.sys.arch, hello.sys.libc);
        let build = builds.resolve(&platform).await.ok().flatten();
        let url = box_routes::agent_binary(&platform);
        let Some(build) = build else {
            self.warn("no orq-agent build for an outdated box; serving it as is", &[("boxId", box_id.into()), ("platform", platform.into())]);
            return true;
        };
        let options = MuxRequestOptions { timeout_ms: UPDATE_TIMEOUT_MS, signal: None };
        let Err(error) = mux.request("agent.update", json!({ "url": url, "sha256": build.sha256 }), options).await else {
            let fields = [("boxId", box_id.into()), ("from", hello.agent_version.as_str().into()), ("to", build.version.into())];
            self.info("orq-agent updating", &fields);
            // The agent restarts; the link drops and comes back with the new version.
            return false;
        };
        if error.code() == Some("BUSY") {
            // Detached processes are running: the protocol is compatible, so serve it now; the agent applies the update once they end.
            self.info("orq-agent update deferred by the box", &[("boxId", box_id.into())]);
            return true;
        }
        self.warn("orq-agent update failed", &[("boxId", box_id.into()), ("code", Logged::or_undefined(error.code()))]);
        reject(socket, BoxRejectCode::AgentOutdated, "This orq-agent is outdated and could not update itself", Some(url));
        false
    }

    async fn establish(self: Rc<Self>, socket: WebSocket, hello: BoxHello, auth: Authenticated, early: EarlyFrames, feed: Feed) -> Result<()> {
        let box_id = auth.box_id.as_str();
        let mut gh = None;
        if let Some(gh_login) = &self.deps.gh_login {
            let login = match self.context(box_id) {
                Ok(context) => gh_login(context).await,
                Err(error) => Err(error),
            };
            match login {
                Ok(login) => gh = login,
                // Without it the box still works; only `gh` in it stays logged out.
                Err(error) => self.warn("box gh login not resolved", &[("boxId", box_id.into()), ("error", error.message().into())]),
            }
        }
        // Authentication awaited (a GitHub OIDC check, a record write): the box may have been revoked or destroyed meanwhile. Check
        // again, synchronously with linking it.
        let current = self.deps.records.get(box_id);
        if self.closed.get() || current.as_ref().is_none_or(|current| self.is_gone(box_id, current)) {
            self.warn("box connection refused", &[("code", "BOX_DESTROYED".into()), ("auth", logged_kind(&hello.auth))]);
            reject(&socket, BoxRejectCode::BoxDestroyed, "This box was destroyed", None);
            if let (Some(credential), Some(_)) = (&auth.credential, &current) {
                // The credential minted for this connect must not outlive the revoke.
                let minted = hash_secret(credential);
                let forget: BoxRecordMutation = Box::new(move |record| {
                    if record.credential_hash.as_ref() == Some(&minted) {
                        record.credential_hash = None;
                    }
                    Ok(())
                });
                if let Err(error) = self.deps.records.update(box_id, forget).await {
                    self.warn("could not clear the box credentials", &[("boxId", box_id.into()), ("error", error.message().into())]);
                }
            }
            return Ok(());
        }
        // Closed meanwhile: its `close` event may be over, so nothing would ever drop the link.
        if !socket.is_open() {
            return Ok(());
        }
        socket.set_max_payload(BOX_LINK_MAX_MESSAGE_BYTES);
        if let Some(previous) = self.link(box_id) {
            // A new connection for the same box replaces the old one.
            let _ = previous.socket.close_with(CLOSE_REPLACED, "replaced by a newer connection");
            self.drop_link(box_id, &previous);
        }
        let paths = box_path_map_for(hello.sys.os);
        let welcomed = self.forward_list(box_id);
        let welcome = BoxControlMessage::Welcome(BoxWelcome {
            box_id: box_id.to_owned(),
            credential: auth.credential.clone(),
            config: BoxAgentConfig {
                paths: paths.clone(),
                heartbeat_ms: self.heartbeat_ms,
                forwards: welcomed.as_deref().cloned().unwrap_or_default(),
                gh,
            },
        });
        socket.send(rt::json::stringify(&welcome))?;

        let connection = self.connection(box_id);
        let (requested, channelled, emitted) = (self.clone(), self.clone(), self.clone());
        let (request_box, channel_box, event_box) = (box_id.to_owned(), box_id.to_owned(), box_id.to_owned());
        let mux = BoxMux::new(
            Rc::new(SocketTransport(socket.clone())),
            MuxHandlers {
                on_request: Some(Rc::new(move |method, params, signal| {
                    let (hub, box_id, method) = (requested.clone(), request_box.clone(), method.to_owned());
                    Box::pin(async move { hub.serve_box_request(&box_id, &method, params, signal).await })
                })),
                on_channel: Some(Rc::new(move |spec| channelled.serve_box_channel(&channel_box, spec))),
                on_event: Some(Rc::new(move |name, data| {
                    if let Some(connection) = emitted.connection(&event_box) {
                        connection.emit_event(name, data);
                    }
                })),
                on_abandon: None,
            },
        );
        let last_seen = Rc::new(Cell::new(self.now()));
        let heartbeat = {
            let (hub, box_id, socket, mux, last_seen) = (self.clone(), box_id.to_owned(), socket.clone(), mux.clone(), last_seen.clone());
            set_interval(self.heartbeat_ms, move || {
                if hub.now() - last_seen.get() > 3 * hub.heartbeat_ms {
                    hub.warn("box link silent; closing it", &[("boxId", box_id.as_str().into())]);
                    let _ = socket.close_with(CLOSE_HEARTBEAT, "heartbeat timeout");
                    socket.terminate();
                    return;
                }
                mux.send_control(BoxControlMessage::Ping { id: hub.now() });
            })
            .unref()
        };
        let link = Rc::new(LiveLink { socket: socket.clone(), mux: mux.clone(), heartbeat });
        self.links.borrow_mut().insert(box_id.to_owned(), link.clone());
        let target: Rc<dyn Fn(Bytes, bool)> = {
            let (hub, socket, mux) = (self.clone(), socket.clone(), mux.clone());
            Rc::new(move |data, binary| {
                last_seen.set(hub.now());
                if binary {
                    return mux.receive_binary(data);
                }
                match parse_control_message(&String::from_utf8_lossy(&data)) {
                    None => drop(socket.close_with(CLOSE_PROTOCOL, "malformed control frame")),
                    Some(BoxControlMessage::Hello(_) | BoxControlMessage::Welcome(_) | BoxControlMessage::Reject(_)) => {}
                    Some(message) => mux.receive_control(message),
                }
            })
        };
        feed.replace(Some(target.clone()));
        let (hub, closing, closing_box) = (self.clone(), link.clone(), box_id.to_owned());
        socket.on_close(move |_, _| hub.drop_link(&closing_box, &closing));
        for (data, binary) in early.take() {
            target(data, binary);
        }

        if !self.handshake_version(box_id, &hello, &mux, &socket).await {
            return Ok(());
        }
        if !self.is_linked(box_id, &link) {
            return Ok(());
        }

        let info = LinkInfo {
            sys: Rc::new(hello.sys.clone()),
            paths,
            agent_version: hello.agent_version.clone(),
            procs: hello.procs.clone(),
            // Unknown values are ignored by whoever checks one.
            capabilities: Some(hello.capabilities.clone().unwrap_or_default()),
            ssh_host_key: hello.ssh_host_key.clone().filter(|key| !key.is_empty()),
            // Wake-on-LAN details (a malformed entry is dropped; absent: not reported).
            nics: hello.nics.as_ref().and_then(parse_box_nics),
        };
        let connection = connection.unwrap_or_else(|| {
            let (hub, watched) = (Rc::downgrade(&self), box_id.to_owned());
            let on_watch_lost: OnWatchLost = Rc::new(move |watch_id, error| {
                if let Some(hub) = hub.upgrade() {
                    let fields = [("boxId", watched.as_str().into()), ("watchId", watch_id.into()), ("code", Logged::or_undefined(error.code()))];
                    hub.warn("box file watch not restored; asking again", &fields);
                }
            });
            let options = LinkedBoxConnectionOptions { replay: Some(true), on_watch_lost: Some(on_watch_lost) };
            let connection = LinkedBoxConnection::new(box_id, info.clone(), options);
            self.connections.borrow_mut().insert(box_id.to_owned(), connection.clone());
            connection
        });
        connection.attach_link(&mux, info, None);
        // A list set during the handshake (no link to send it on) differs from the welcome's: sent now.
        let listed = self.forward_list(box_id);
        let same = matches!((&listed, &welcomed), (Some(listed), Some(welcomed)) if Rc::ptr_eq(listed, welcomed));
        if !same {
            let list = |forwards: Option<Rc<Vec<BoxForwardSpec>>>| forwards.as_deref().cloned().unwrap_or_default();
            rt::spawn(self.clone().send_forward_changes(box_id.to_owned(), mux, list(welcomed), list(listed), false)).detach();
        }
        self.touch_record(box_id, Some(&hello));
        let fields = [("boxId", box_id.into()), ("agentVersion", hello.agent_version.as_str().into()), ("auth", logged_kind(&hello.auth))];
        self.info("box connected", &fields);
        self.changes.emit(&(box_id.to_owned(), true));
        self.ensure_relay(box_id, &connection).await;
        Ok(())
    }

    /// The first message of a connect socket.
    fn on_hello(self: &Rc<Self>, socket: &WebSocket, data: &Bytes, binary: bool, early: &EarlyFrames, feed: &Feed) {
        let hello = if binary { None } else { parse_control_message(&String::from_utf8_lossy(data)) };
        let Some(BoxControlMessage::Hello(hello)) = hello else {
            let _ = socket.close_with(CLOSE_PROTOCOL, "expected hello");
            return;
        };
        if hello.protocol != BOX_PROTOCOL_VERSION {
            return reject(socket, BoxRejectCode::ProtocolMismatch, &format!("The daemon speaks box protocol {BOX_PROTOCOL_VERSION}"), None);
        }
        if self.deps.enabled.as_ref().is_some_and(|enabled| !enabled()) {
            return reject(socket, BoxRejectCode::BoxesDisabled, "The Ephemeral AI VMs plugin is disabled", None);
        }
        let (this, socket, early, feed) = (self.clone(), socket.clone(), early.clone(), feed.clone());
        rt::spawn(async move {
            let result = this.authenticate(&hello.auth).await;
            if !socket.is_open() {
                return;
            }
            let auth = match result {
                Ok(auth) => auth,
                Err(refusal) => {
                    this.warn("box connection refused", &[("code", refusal.code.as_str().into()), ("auth", logged_kind(&hello.auth))]);
                    return reject(&socket, refusal.code, &refusal.message, None);
                }
            };
            if let Err(error) = this.clone().establish(socket.clone(), hello, auth, early, feed).await {
                this.warn("box connection failed", &[("error", error.message().into())]);
                socket.terminate();
            }
        })
        .detach();
    }
}

/// A hub without any box yet.
pub fn create_box_hub(deps: BoxHubDeps) -> Rc<dyn BoxHubServer> {
    Rc::new_cyclic(|this| Hub {
        this: this.clone(),
        heartbeat_ms: deps.heartbeat_ms.unwrap_or(BOX_HEARTBEAT_MS),
        deps,
        connections: RefCell::default(),
        links: RefCell::default(),
        relays: RefCell::default(),
        forwards: RefCell::default(),
        revoked: RefCell::default(),
        request_handlers: RefCell::default(),
        channel_handlers: RefCell::default(),
        changes: Emitter::new(),
        closed: Cell::new(false),
    })
}

#[async_trait(?Send)]
impl BoxHubServer for Hub {
    fn accept_web_socket(&self, socket: WebSocket) {
        if self.closed.get() {
            let _ = socket.close_with(1001, "daemon shutting down");
            return;
        }
        let Some(hub) = self.this.upgrade() else { return };
        // Nothing large is accepted until the hello is authenticated.
        socket.set_max_payload(BOX_PRE_AUTH_MAX_MESSAGE_BYTES);
        // Frames that arrive while the hello is being authenticated are kept in order (up to EARLY_MAX_BYTES) and handed to the link once
        // it exists.
        let early = EarlyFrames::default();
        let early_bytes = Cell::new(0);
        let feed = Feed::default();
        let got_hello = Rc::new(Cell::new(false));
        let (waiting, silent) = (got_hello.clone(), socket.clone());
        let hello_timer = set_timeout(HELLO_TIMEOUT_MS, move || {
            if !waiting.get() {
                let _ = silent.close_with(CLOSE_POLICY, "no hello");
            }
        })
        .unref();
        socket.on_error(|_| {});
        let timer = hello_timer.clone();
        socket.on_close(move |_, _| timer.clear());
        let from = socket.clone();
        socket.on_message(move |data, binary| {
            let target = feed.borrow().clone();
            if let Some(target) = target {
                return target(data.clone(), binary);
            }
            if got_hello.replace(true) {
                early_bytes.set(early_bytes.get() + data.len());
                if early_bytes.get() > EARLY_MAX_BYTES {
                    early.borrow_mut().clear();
                    let _ = from.close_with(CLOSE_POLICY, "too much data before the welcome");
                    return;
                }
                early.borrow_mut().push((data.clone(), binary));
                return;
            }
            hello_timer.clear();
            hub.on_hello(&from, data, binary, &early, &feed);
        });
    }
    async fn authorize_download(&self, headers: &HttpHeaders) -> Option<String> {
        let header = |name: &str| headers.value(name).and_then(HeaderValue::first);
        let authorization = header("authorization").filter(|authorization| !authorization.is_empty())?;
        if let Some(oidc) = parse_github_oidc_authorization(Some(authorization), header("x-orq-box-id")) {
            let result = self.verify_oidc(&oidc.box_id, &oidc.jwt).await.ok()?;
            return result.ok().map(|auth| auth.box_id);
        }
        let found = rt::re!(r"^Bearer\s+(\S+)$", "i").exec(rt::str16::trim(authorization))?;
        let secret = found.str(1);
        let box_id = box_id_of_secret(secret)?;
        let record = self.deps.records.get(&box_id).filter(|record| !self.is_gone(&box_id, record))?;
        if secret_matches(secret, record.credential_hash.as_deref()) {
            return Some(box_id);
        }
        // The bootstrap token also downloads (the bootstrap script fetches the agent before its first connect); downloading does not
        // consume it.
        let allowed = secret_matches(secret, record.bootstrap_token_hash.as_deref()) && bootstrap_expiry(&record).is_some_and(|expires| expires > self.now());
        allowed.then_some(box_id)
    }
    fn builds(&self) -> Option<Rc<dyn BoxAgentBuilds>> {
        self.deps.builds.clone()
    }
    fn disconnect_all(&self, reason: &str) {
        let links: Vec<_> = self.links.borrow().clone().into_iter().collect();
        for (box_id, link) in links {
            // A plain close: the box redials and its next hello gets the BOXES_DISABLED reject.
            let _ = link.socket.close_with(CLOSE_POLICY, &*rt::str16::slice(reason, 0, 120));
            self.drop_link(&box_id, &link);
        }
    }
    async fn close(&self) {
        self.closed.set(true);
        let links: Vec<_> = self.links.borrow().clone().into_iter().collect();
        for (box_id, link) in links {
            let _ = link.socket.close_with(1001, "daemon shutting down");
            self.drop_link(&box_id, &link);
        }
        let relays: Vec<_> = self.relays.borrow().values().cloned().collect();
        rt::promise::all_settled(relays.into_iter().map(|relay| async move { relay.close().await })).await;
        self.relays.take();
    }
}

/// Runs its closure when dropped.
struct Finally<F: FnMut()>(F);
impl<F: FnMut()> Drop for Finally<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

#[async_trait(?Send)]
impl BoxHub for Hub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.connections.borrow().get(box_id).map(|connection| connection.clone() as Rc<dyn BoxConnection>)
    }
    async fn wait_connected(&self, box_id: &str, options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        if let Some(existing) = self.connection(box_id).filter(|connection| connection.connected()) {
            return Ok(existing);
        }
        let aborted = || Error::from(BoxError::new("ABORTED", "Aborted"));
        if options.signal.as_ref().is_some_and(AbortSignal::aborted) {
            return Err(aborted());
        }
        let done: Deferred<Result<Rc<LinkedBoxConnection>>> = Deferred::new();
        let timer = options.timeout_ms.map(|timeout_ms| {
            let (late, message) = (done.clone(), format!("Box {box_id} did not connect within {timeout_ms} ms"));
            set_timeout(timeout_ms, move || _ = late.reject(BoxError::new("BOX_CONNECT_TIMEOUT", message).into()))
        });
        let abort = options.signal.map(|signal| {
            let gone = done.clone();
            let listener = signal.on_abort(move |_| _ = gone.reject(aborted()));
            (signal, listener)
        });
        let (this, wanted, ready) = (self.this.clone(), box_id.to_owned(), done.clone());
        let change = self.changes.on(move |(id, connected)| {
            if *id != wanted || !connected {
                return;
            }
            if let Some(connection) = this.upgrade().and_then(|hub| hub.connection(id)) {
                ready.resolve(Ok(connection));
            }
        });
        let _cleanup = Finally(move || {
            change.off();
            if let Some(timer) = &timer {
                timer.clear();
            }
            if let Some((signal, listener)) = &abort {
                signal.off(*listener);
            }
        });
        Ok(done.promise().await?)
    }
    async fn issue_bootstrap_token(&self, box_id: &str, ttl_ms: i64) -> Result<String> {
        let token = mint_box_secret(box_id);
        let (token_hash, clock) = (hash_secret(&token), self.clock());
        let store: BoxRecordMutation = Box::new(move |record| {
            record.bootstrap_token_hash = Some(token_hash);
            record.bootstrap_expires_at = Some(rt::date::iso(clock() + ttl_ms));
            Ok(())
        });
        self.deps.records.update(box_id, store).await?;
        self.revoked.borrow_mut().shift_remove(box_id);
        Ok(token)
    }
    async fn revoke(&self, box_id: &str) -> Result<()> {
        self.revoked.borrow_mut().insert(box_id.to_owned());
        if let Some(link) = self.link(box_id) {
            let _ = link.socket.close_with(CLOSE_REVOKED, "box revoked");
            self.drop_link(box_id, &link);
        }
        let relay = self.relays.borrow_mut().shift_remove(box_id);
        if let Some(relay) = relay {
            relay.close().await;
        }
        let connection = self.connections.borrow_mut().shift_remove(box_id);
        if let Some(connection) = connection {
            connection.reject_waiters(BoxError::new("BOX_DESTROYED", "The box was revoked").into());
        }
        self.forwards.borrow_mut().shift_remove(box_id);
        if self.deps.records.get(box_id).is_some() {
            let clear: BoxRecordMutation = Box::new(|record| {
                record.credential_hash = None;
                record.bootstrap_token_hash = None;
                record.bootstrap_expires_at = None;
                Ok(())
            });
            if let Err(error) = self.deps.records.update(box_id, clear).await {
                self.warn("could not clear the box credentials", &[("boxId", box_id.into()), ("error", error.message().into())]);
            }
        }
        Ok(())
    }
    async fn set_forwards(&self, box_id: &str, forwards: Vec<BoxForwardSpec>, options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        let previous = self.forwards.borrow_mut().insert(box_id.to_owned(), Rc::new(forwards.clone()));
        // Sent on the link itself, not through the connection: the welcome's list re-establishes the forwards on a reconnect, so the
        // connection must not replay them (a removed one would return).
        let mux = self.connection(box_id).and_then(|connection| connection.current_mux());
        let (Some(mux), Some(this)) = (mux, self.this.upgrade()) else { return Ok(Vec::new()) };
        let previous = previous.as_deref().cloned().unwrap_or_default();
        Ok(rt::spawn(this.send_forward_changes(box_id.to_owned(), mux, previous, forwards, options.relisten)).await)
    }
    fn handle_raw(&self, method: &str, handler: BoxRawRequestHandler) {
        self.request_handlers.borrow_mut().insert(method.to_owned(), handler);
    }
    fn handle_channel(&self, kind: BoxChannelKind, handler: BoxChannelHandler) {
        self.channel_handlers.borrow_mut().insert(kind, handler);
    }
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        self.changes.on(move |(box_id, connected)| listener(box_id, *connected))
    }
}
