//! Port of apps/daemon/src/devices/hosts/vphone/bridge.ts: the vphone streaming bridge, a loopback HTTP + WebSocket server in the daemon, one
//! per vphone host, that speaks the serve-sim endpoints the Device panel already uses, so a research VM streams and takes input through the
//! ordinary hub proxy (`DeviceHost::hub_origin` points here; the proxy adds `hub_token` as `Authorization: Bearer`, which every request must
//! carry).
//!
//! | serve-sim (panel side) | vphone (VM side, through the box forward) |
//! |---|---|
//! | `GET /vendor/serve-sim/helper/<id>/stream.avcc` | `WS /v1/host/screen`: one `{codec:"h264", box, fps, bitrate, key}` pull per frame; each answer re-emitted as avcc envelopes (`screen_protocol.rs`) |
//! | `GET /vendor/serve-sim/helper/<id>/stream.mjpeg` | `screen.screenshot` JPEGs as `multipart/x-mixed-replace` parts |
//! | `POST /vendor/serve-sim/api/screenshot?device=<id>` | one `screen.screenshot` JPEG (the fleet view's thumbnail, through the daemon or the hub proxy) |
//! | `WS /vendor/serve-sim/helper/ws?device=<id>` | `WS /v1/events`: `0x83` admitted and `0x82` screen config down; `0x03` touch → `input.touch {phase, x, y, normalized: true}`, `0x04` button → `input.button`, `0x06` key → `input.hid {page: 7, usage, down}`, a text frame `{"type":"text","text"}` → `input.type` |
//!
//! Input is sent one request at a time (vphoned runs requests concurrently; touches must stay in order), and queued moves collapse into the
//! latest. Frames are pulled only while the client keeps up, so a slow viewer never builds a backlog.
use super::agent_actions::VphoneScreenSize;
use super::guest_client::VphoneGuestClient;
use rt::console::Logger;
use rt::http::Server;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use ws::WebSocketServer;

/// serve-sim helper socket tags (`packages/ui/src/components/device/stream/serveSimInput.ts`).
const TAG_TOUCH: u8 = 0x03;
const TAG_BUTTON: u8 = 0x04;
const TAG_KEY: u8 = 0x06;
const TAG_SCREEN_CONFIG: u8 = 0x82;
const TAG_INPUT_ADMITTED: u8 = 0x83;

/// USB HID keyboard page.
const HID_KEYBOARD_PAGE: i64 = 7;

/// A VM the bridge serves.
#[derive(Clone)]
pub struct VphoneBridgeDevice {
    pub client: Rc<VphoneGuestClient>,
    /// The screen in points (portrait), when known.
    pub screen: Option<VphoneScreenSize>,
}

struct VphoneStreamTuning {
    /// The box frames are fitted into (no enlarging).
    box_: [i64; 2],
    fps: i64,
    bitrate: i64,
    /// Least time between two MJPEG screenshots.
    mjpeg_interval_ms: i64,
}
const DEFAULT_STREAM_TUNING: VphoneStreamTuning = VphoneStreamTuning { box_: [1600, 1600], fps: 30, bitrate: 6_000_000, mjpeg_interval_ms: 250 };

/// What [`VphoneBridge::new`] takes.
#[derive(Clone)]
pub struct VphoneBridgeOptions {
    /// What the proxy sends as `Authorization: Bearer`.
    pub token: String,
    /// A device the bridge serves (`orq-<leaseId>`), or `None`.
    pub device: Rc<dyn Fn(&str) -> Option<VphoneBridgeDevice>>,
    pub logger: Rc<dyn Logger>,
}

/// Pulls in flight at once on `/v1/host/screen` (vphoned refuses more than 16 waiting).
const MAX_IN_FLIGHT: i64 = 2;
const MAX_INPUT_QUEUE: usize = 256;
const INPUT_PATH: &str = "/vendor/serve-sim/helper/ws";
const SCREENSHOT_PATH: &str = "/vendor/serve-sim/api/screenshot";
const SCREENSHOT_TIMEOUT_MS: i64 = 30_000;

/// A stream or input socket being served.
trait BridgeSession {
    fn close(&self);
}

/// The bridge of one vphone host.
pub struct VphoneBridge {
    this: Weak<Self>,
    options: VphoneBridgeOptions,
    server: RefCell<Option<Server>>,
    /// No server of its own, no compression, messages of 64 KiB at most; made by `start`.
    wss: RefCell<Option<WebSocketServer>>,
    origin: RefCell<Option<String>>,
    closed: Cell<bool>,
    sessions: RefCell<Vec<Rc<dyn BridgeSession>>>,
}
impl VphoneBridge {
    /// Nothing listens before [`VphoneBridge::start`].
    pub fn new(options: VphoneBridgeOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            options,
            server: RefCell::default(),
            wss: RefCell::default(),
            origin: RefCell::default(),
            closed: Cell::new(false),
            sessions: RefCell::default(),
        })
    }

    /// Listen on 127.0.0.1 (an OS-chosen port); answers the origin. Fails once closed.
    pub async fn start(&self) -> rt::Result<String> {
        todo!()
    }

    /// `http://127.0.0.1:<port>` while listening.
    pub fn origin(&self) -> Option<String> {
        self.origin.borrow().clone()
    }

    /// End every stream and socket and stop listening, for good.
    pub async fn close(&self) {
        todo!()
    }
}
