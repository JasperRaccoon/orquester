//! Port of apps/daemon/src/boxes/hub/hub.ts
//!
//! The daemon's side of every box link ([`BoxHub`], contracts.rs): accepts the connect WebSocket, authenticates the box's `hello`, runs
//! the version handshake, and keeps one [`BoxConnection`] per box valid across reconnects. Box → host requests and box-opened channels
//! go to the registered handlers. Each box that has connected gets a local relay socket for the agent host.
//!
//! Never logs a control frame's params, env or results, nor any token.
use super::builds::BoxAgentBuilds;
use super::relay::BoxRelayServer;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxChannelKind, BoxForwardSpec, BoxGhConfig};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxForwardOutcome, BoxHub, BoxRawRequestHandler, BoxRequestContext, BoxSetForwardsOptions, BoxWaitConnectedOptions,
    VerifyGithubOidc,
};
use orq_boxes_client_1::boxes::client::connection::LinkedBoxConnection;
use orq_boxes_client_1::boxes::client::mux::BoxMux;
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::store::BoxRecordMutation;
use rt::console::Logged;
use rt::events::{Emitter, Subscription};
use rt::http::HttpHeaders;
use rt::time::Timer;
use rt::{LocalBoxFuture, Result};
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

struct LiveLink {
    socket: WebSocket,
    mux: Rc<BoxMux>,
    heartbeat: Timer,
}

struct Hub {
    /// Itself, for what outlives a `&self` call (socket listeners, timers, mux handlers).
    this: Weak<Hub>,
    deps: BoxHubDeps,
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

/// A hub without any box yet.
pub fn create_box_hub(deps: BoxHubDeps) -> Rc<dyn BoxHubServer> {
    Rc::new_cyclic(|this| Hub {
        this: this.clone(),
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
        todo!()
    }
    async fn authorize_download(&self, headers: &HttpHeaders) -> Option<String> {
        todo!()
    }
    fn builds(&self) -> Option<Rc<dyn BoxAgentBuilds>> {
        self.deps.builds.clone()
    }
    fn disconnect_all(&self, reason: &str) {
        todo!()
    }
    async fn close(&self) {
        todo!()
    }
}

#[async_trait(?Send)]
impl BoxHub for Hub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.connections.borrow().get(box_id).map(|connection| connection.clone() as Rc<dyn BoxConnection>)
    }
    async fn wait_connected(&self, box_id: &str, options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        todo!()
    }
    async fn issue_bootstrap_token(&self, box_id: &str, ttl_ms: i64) -> Result<String> {
        todo!()
    }
    async fn revoke(&self, box_id: &str) -> Result<()> {
        todo!()
    }
    async fn set_forwards(&self, box_id: &str, forwards: Vec<BoxForwardSpec>, options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        todo!()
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
