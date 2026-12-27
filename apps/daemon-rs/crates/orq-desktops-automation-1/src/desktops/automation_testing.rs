//! Port of apps/daemon/src/desktops/automation-testing.ts
//!
//! Test doubles for desktop automation: a [`DesktopAutomation`] that records what it was asked to do (no X server), and a screenshot
//! encoder that fits the long edge the way the image workers do.
use super::automation::types::{DesktopAutomation, DesktopCapture, DesktopWaitOptions, DesktopWaitResult, XButton};
use super::automation_service::{DesktopScreenshotEncoder, EncodedDesktopScreenshot};
use async_trait::async_trait;
use bytes::Bytes;
use orq_api_5::api_pkg::{DesktopModifier, DesktopPoint, DesktopRect, DesktopScreenshotMimeType, DesktopScrollDirection, DesktopSize, DesktopWaitFor};
use orq_desktops_x11_1::desktops::automation::pixels::{DesktopPixelFormat, ImageByteOrder};
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::num::round_i64;
use rt::{LocalBoxFuture, Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// TS `Omit<DesktopWaitOptions, "signal">`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FakeWaitOptions {
    pub r#for: DesktopWaitFor,
    pub idle_ms: i64,
    pub not_before: Option<i64>,
    pub since: Option<i64>,
    pub region: Option<DesktopRect>,
    pub timeout_ms: i64,
}
impl From<&DesktopWaitOptions> for FakeWaitOptions {
    fn from(options: &DesktopWaitOptions) -> Self {
        let DesktopWaitOptions { r#for, idle_ms, not_before, since, region, timeout_ms, signal: _ } = *options;
        Self { r#for, idle_ms, not_before, since, region, timeout_ms }
    }
}

/// One recorded call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeAutomationCall {
    Move { x: i64, y: i64 },
    Button { button: XButton, down: bool },
    Click { x: i64, y: i64, button: XButton, count: i64, modifiers: Vec<DesktopModifier> },
    Drag { from: DesktopPoint, to: DesktopPoint, button: XButton },
    Scroll { at: Option<DesktopPoint>, direction: DesktopScrollDirection, amount: i64 },
    Key { combo: String, repeat: i64 },
    Type { text: String },
    SetClipboard { text: String },
    Capture { region: Option<DesktopRect> },
    Wait { options: FakeWaitOptions },
}

/// [`FakeDesktopAutomation::during_type`].
pub type DuringType = Rc<dyn Fn(Option<AbortSignal>) -> LocalBoxFuture<'static, Result<()>>>;

/// The recording engine, shared as `Rc`; its fields are the test's to read and set.
pub struct FakeDesktopAutomation {
    pub closed: Cell<bool>,
    pub closes: Cell<i64>,
    pub owns_clipboard: Cell<bool>,
    pub display: Cell<DesktopSize>,
    pub cursor: Cell<DesktopPoint>,
    pub sequence: Cell<i64>,
    pub clipboard: RefCell<String>,
    pub calls: RefCell<Vec<FakeAutomationCall>>,
    /// Runs inside `type` with its signal, after the call is recorded (a test holds the input in flight).
    pub during_type: RefCell<Option<DuringType>>,
    /// When set, `close()` resolves only once it does (a server slow to take the clean-up).
    pub closing: RefCell<Option<Promise<()>>>,
}
impl FakeDesktopAutomation {
    /// A 1280×800 display with the cursor at (5, 5) and the screen sequence at 41.
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            closed: Cell::new(false),
            closes: Cell::new(0),
            owns_clipboard: Cell::new(false),
            display: Cell::new(DesktopSize { width: 1280, height: 800 }),
            cursor: Cell::new(DesktopPoint { x: 5, y: 5 }),
            sequence: Cell::new(41),
            clipboard: RefCell::default(),
            calls: RefCell::default(),
            during_type: RefCell::default(),
            closing: RefCell::default(),
        })
    }

    /// The input calls only (no captures or waits).
    pub fn input(&self) -> Vec<FakeAutomationCall> {
        let read = |call: &&FakeAutomationCall| !matches!(call, FakeAutomationCall::Capture { .. } | FakeAutomationCall::Wait { .. });
        self.calls.borrow().iter().filter(read).cloned().collect()
    }

    /// An input call: refused with the signal's reason once that aborted, else recorded.
    fn record(&self, signal: Option<&AbortSignal>, call: FakeAutomationCall) -> Result<()> {
        signal.map_or(Ok(()), AbortSignal::throw_if_aborted)?;
        self.calls.borrow_mut().push(call);
        Ok(())
    }
}
/// Input with an aborted signal never starts, as the engine's queue has it.
#[async_trait(?Send)]
impl DesktopAutomation for FakeDesktopAutomation {
    fn size(&self) -> DesktopSize {
        self.display.get()
    }
    fn seq(&self) -> i64 {
        self.sequence.get()
    }
    async fn pointer(&self) -> Result<DesktopPoint> {
        Ok(self.cursor.get())
    }
    async fn capture(&self, region: Option<DesktopRect>) -> Result<DesktopCapture> {
        self.calls.borrow_mut().push(FakeAutomationCall::Capture { region });
        let display = self.size();
        let rect = region.unwrap_or(DesktopRect { x: 0, y: 0, width: display.width, height: display.height });
        Ok(DesktopCapture {
            width: rect.width,
            height: rect.height,
            origin: DesktopPoint { x: rect.x, y: rect.y },
            pixels: Bytes::new(),
            format: DesktopPixelFormat { byte_order: ImageByteOrder::Lsb, red_mask: 0xff0000, green_mask: 0xff00, blue_mask: 0xff },
            seq: self.sequence.get(),
            display,
            cursor: self.cursor.get(),
        })
    }
    async fn wait(&self, options: DesktopWaitOptions) -> Result<DesktopWaitResult> {
        self.calls.borrow_mut().push(FakeAutomationCall::Wait { options: (&options).into() });
        // A change wait since an earlier sequence than this engine's own has its change already.
        let changed = options.r#for == DesktopWaitFor::Change && options.since.is_some_and(|since| since < self.sequence.get());
        Ok(DesktopWaitResult { changed, timed_out: false, seq: self.sequence.get(), waited_ms: if changed { 0 } else { 1_200 } })
    }
    async fn r#move(&self, x: i64, y: i64, signal: Option<AbortSignal>) -> Result<()> {
        self.record(signal.as_ref(), FakeAutomationCall::Move { x, y })?;
        self.cursor.set(DesktopPoint { x, y });
        Ok(())
    }
    async fn button(&self, button: XButton, down: bool, signal: Option<AbortSignal>) -> Result<()> {
        self.record(signal.as_ref(), FakeAutomationCall::Button { button, down })
    }
    async fn click(&self, x: i64, y: i64, button: XButton, count: i64, modifiers: &[DesktopModifier], signal: Option<AbortSignal>) -> Result<()> {
        self.record(signal.as_ref(), FakeAutomationCall::Click { x, y, button, count, modifiers: modifiers.to_vec() })?;
        self.cursor.set(DesktopPoint { x, y });
        self.sequence.set(self.sequence.get() + 1);
        Ok(())
    }
    async fn drag(&self, from: DesktopPoint, to: DesktopPoint, button: XButton, _modifiers: &[DesktopModifier], signal: Option<AbortSignal>) -> Result<()> {
        self.record(signal.as_ref(), FakeAutomationCall::Drag { from, to, button })
    }
    async fn scroll(
        &self,
        at: Option<DesktopPoint>,
        direction: DesktopScrollDirection,
        amount: i64,
        _modifiers: &[DesktopModifier],
        signal: Option<AbortSignal>,
    ) -> Result<()> {
        self.record(signal.as_ref(), FakeAutomationCall::Scroll { at, direction, amount })
    }
    async fn key(&self, combo: &str, repeat: i64, signal: Option<AbortSignal>) -> Result<()> {
        self.record(signal.as_ref(), FakeAutomationCall::Key { combo: combo.into(), repeat })
    }
    async fn r#type(&self, text: &str, signal: Option<AbortSignal>) -> Result<()> {
        self.record(signal.as_ref(), FakeAutomationCall::Type { text: text.into() })?;
        let during_type = self.during_type.borrow().clone();
        match during_type {
            Some(during_type) => during_type(signal).await,
            None => Ok(()),
        }
    }
    async fn get_clipboard(&self) -> Result<String> {
        Ok(self.clipboard.borrow().clone())
    }
    async fn set_clipboard(&self, text: &str, signal: Option<AbortSignal>) -> Result<()> {
        self.record(signal.as_ref(), FakeAutomationCall::SetClipboard { text: text.into() })?;
        *self.clipboard.borrow_mut() = text.into();
        self.owns_clipboard.set(true);
        Ok(())
    }
    fn on_resize(&self, _listener: Rc<dyn Fn(DesktopSize)>) -> Subscription {
        Subscription::new(|| {})
    }
    async fn close(&self) -> Result<()> {
        self.closed.set(true);
        self.closes.set(self.closes.get() + 1);
        let closing = self.closing.borrow().clone();
        if let Some(closing) = closing {
            closing.await;
        }
        Ok(())
    }
    fn closed(&self) -> bool {
        self.closed.get()
    }
    fn owns_clipboard(&self) -> bool {
        self.owns_clipboard.get()
    }
}

/// PNG bytes (`png:<w>x<h>`) scaled so the long edge fits `max_size`, as the image workers' encoder does.
pub fn fake_screenshot_encoder() -> DesktopScreenshotEncoder {
    Rc::new(|capture: DesktopCapture, max_size| {
        let scale = f64::max(1.0, capture.width.max(capture.height) as f64 / max_size as f64);
        let width = round_i64(capture.width as f64 / scale);
        let height = round_i64(capture.height as f64 / scale);
        let data = Bytes::from(format!("png:{width}x{height}"));
        Box::pin(async move { Ok(EncodedDesktopScreenshot { mime_type: DesktopScreenshotMimeType::Png, data, width, height, scale }) })
    })
}
