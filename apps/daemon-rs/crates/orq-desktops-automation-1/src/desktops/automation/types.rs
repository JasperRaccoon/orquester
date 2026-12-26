//! Port of apps/daemon/src/desktops/automation/types.ts
//!
//! The desktop automation engine's interface: one per running desktop, its own X11 connection, capture + XTEST input +
//! DAMAGE-driven waits + the CLIPBOARD selection. The engine (`engine.rs`) implements it; the manager owns one per desktop.
use async_trait::async_trait;
use bytes::Bytes;
use orq_api_5::api_pkg::{DesktopModifier, DesktopPoint, DesktopRect, DesktopScrollDirection, DesktopSize, DesktopWaitFor};
use orq_desktops_x11_1::desktops::automation::pixels::DesktopPixelFormat;
use orq_devices_2::devices::image_pool::PixelImage;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::stream::Duplex;
use rt::{ErrorClass, LocalBoxFuture, Result};
use std::borrow::Cow;
use std::rc::Rc;

/// [`DesktopAutomationTarget::connect`].
pub type ConnectDisplay = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Duplex>>>;
/// [`DesktopAutomationTarget::read_authority`].
pub type ReadAuthority = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Vec<u8>>>>;

/// How the engine reaches a display: as the window tracker does (`DesktopWindowTrackerOptions`).
#[derive(Clone)]
pub struct DesktopAutomationTarget {
    /// X display number.
    pub display: i64,
    /// A stream to the display's X socket (this machine's `/tmp/.X11-unix/X<n>`, or a VM's over the box link).
    pub connect: ConnectDisplay,
    /// The desktop's MIT-MAGIC-COOKIE-1 authority file bytes.
    pub read_authority: ReadAuthority,
}

/// A raw capture: the server's 32-bit pixels, row-major, converted to RGB only in the image workers (`pixels.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopCapture {
    pub width: i64,
    pub height: i64,
    /// The captured rectangle's top-left in display pixels.
    pub origin: DesktopPoint,
    /// width × height × 4 bytes in `format`. Encoding takes the capture by value: the pixels move to the image worker, not copied.
    pub pixels: Bytes,
    pub format: DesktopPixelFormat,
    /// The screen sequence when the capture was taken.
    pub seq: i64,
    /// The display size at capture time.
    pub display: DesktopSize,
    pub cursor: DesktopPoint,
}
/// TS `Pick<DesktopCapture, "width" | "height" | "pixels" | "format">`: the part the encoder takes.
impl From<DesktopCapture> for PixelImage {
    fn from(capture: DesktopCapture) -> Self {
        Self { width: capture.width, height: capture.height, pixels: capture.pixels, format: capture.format }
    }
}

/// [`DesktopAutomation::wait`]'s options.
#[derive(Clone, Debug)]
pub struct DesktopWaitOptions {
    pub r#for: DesktopWaitFor,
    /// idle: how long the region must stay still.
    pub idle_ms: i64,
    /// idle: the stillness is counted from this time (`now_ms()`) or from the region's last change, whichever is later; default the
    /// wait's start. So a screen that is already still waits `idle_ms` more ("still for N ms from now"), and a wait right after
    /// input gives the app that long to start redrawing before it counts as settled.
    pub not_before: Option<i64>,
    /// change: a change after this sequence (default: the current one). May be negative: before everything the engine saw.
    pub since: Option<i64>,
    /// Display pixels, watched at the damage grid's 16×16 block granularity (a change in a block it touches counts).
    pub region: Option<DesktopRect>,
    pub timeout_ms: i64,
    pub signal: Option<AbortSignal>,
}
impl DesktopWaitOptions {
    /// The required fields; the rest absent.
    pub fn new(r#for: DesktopWaitFor, idle_ms: i64, timeout_ms: i64) -> Self {
        Self { r#for, idle_ms, not_before: None, since: None, region: None, timeout_ms, signal: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopWaitResult {
    pub changed: bool,
    pub timed_out: bool,
    pub seq: i64,
    pub waited_ms: i64,
}

/// X pointer buttons: 1 left, 2 middle, 3 right, 4/5 wheel up/down, 6/7 wheel left/right. The engine refuses any other number.
pub type XButton = u8;

/// The engine, shared as `Rc<dyn DesktopAutomation>`. A call starts when its future is first polled: `rt::spawn` it to start it
/// without awaiting.
///
/// Input runs one call at a time. Its `signal` (the service's: the user took over, or the caller went away) stops a call that has not
/// started, or one running between its steps (characters, drag steps, clicks, repeats); what it pressed is released and it rejects
/// with the signal's reason. Dropping the future of a call that started does not stop
/// it (it runs on by itself, as a JS promise does): only `signal` does.
#[async_trait(?Send)]
pub trait DesktopAutomation {
    /// The display size now.
    fn size(&self) -> DesktopSize;
    /// The current screen sequence.
    fn seq(&self) -> i64;
    /// Where the pointer is.
    async fn pointer(&self) -> Result<DesktopPoint>;
    /// The screen, or a region of it.
    async fn capture(&self, region: Option<DesktopRect>) -> Result<DesktopCapture>;
    /// Wait for the screen to settle or to change.
    async fn wait(&self, options: DesktopWaitOptions) -> Result<DesktopWaitResult>;
    /// Move the pointer.
    async fn r#move(&self, x: i64, y: i64, signal: Option<AbortSignal>) -> Result<()>;
    /// Press/release one button at the current pointer position.
    async fn button(&self, button: XButton, down: bool, signal: Option<AbortSignal>) -> Result<()>;
    /// Click `count` times (1–3) at (x, y) with `modifiers` held.
    async fn click(&self, x: i64, y: i64, button: XButton, count: i64, modifiers: &[DesktopModifier], signal: Option<AbortSignal>) -> Result<()>;
    /// Press at `from`, move to `to` in steps, release.
    async fn drag(&self, from: DesktopPoint, to: DesktopPoint, button: XButton, modifiers: &[DesktopModifier], signal: Option<AbortSignal>) -> Result<()>;
    /// `amount` wheel clicks at a point (or the current position) in a direction.
    async fn scroll(
        &self,
        at: Option<DesktopPoint>,
        direction: DesktopScrollDirection,
        amount: i64,
        modifiers: &[DesktopModifier],
        signal: Option<AbortSignal>,
    ) -> Result<()>;
    /// A `+`-separated combo ("ctrl+shift+t"), `repeat` times. A [`DesktopAutomationError`] (`INVALID_ARGUMENT`) for an unknown key name.
    async fn key(&self, combo: &str, repeat: i64, signal: Option<AbortSignal>) -> Result<()>;
    /// Type Unicode text (`\n` → Return, `\t` → Tab).
    async fn r#type(&self, text: &str, signal: Option<AbortSignal>) -> Result<()>;
    /// The CLIPBOARD selection's text ("" when nobody owns it).
    async fn get_clipboard(&self) -> Result<String>;
    /// Queued with input; `signal` as for input.
    async fn set_clipboard(&self, text: &str, signal: Option<AbortSignal>) -> Result<()>;
    /// Fires when the display size changes; `off()` on the subscription (TS: the returned function) stops it.
    fn on_resize(&self, listener: Rc<dyn Fn(DesktopSize)>) -> Subscription;
    /// Release everything held, give up the selection, close the connection. Idempotent; `closed()` is true from the first poll on.
    async fn close(&self) -> Result<()>;
    /// The connection dropped, or `close` was called (the engine is unusable; open a new one).
    fn closed(&self) -> bool;
    /// It owns the CLIPBOARD selection (from `set_clipboard` until another client takes it or it closes): closing it loses what was
    /// copied, so the idle close leaves it open.
    fn owns_clipboard(&self) -> bool;
}

rt::string_enum! {
    pub enum DesktopAutomationErrorCode {
        DesktopUnsupportedVisual = "DESKTOP_UNSUPPORTED_VISUAL",
        InvalidArgument = "INVALID_ARGUMENT",
        ClipboardUnavailable = "CLIPBOARD_UNAVAILABLE",
        DesktopNotRunning = "DESKTOP_NOT_RUNNING",
    }
}

/// A refusal the routes map to an HTTP error with `code`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopAutomationError {
    pub code: DesktopAutomationErrorCode,
    pub message: String,
}
impl DesktopAutomationError {
    pub fn new(code: DesktopAutomationErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
impl ErrorClass for DesktopAutomationError {
    fn name(&self) -> Cow<'static, str> {
        "DesktopAutomationError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
}

/// Opens an engine for a target (the manager calls this; tests inject a fake).
pub type OpenDesktopAutomation = Rc<dyn Fn(DesktopAutomationTarget) -> LocalBoxFuture<'static, Result<Rc<dyn DesktopAutomation>>>>;
