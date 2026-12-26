//! Port of apps/daemon/src/desktops/automation-testing.ts
//!
//! Test doubles for desktop automation: a [`DesktopAutomation`] that records what it was asked to do (no X server), and a screenshot
//! encoder that fits the long edge the way the image workers do.
use super::automation::types::{DesktopAutomation, DesktopCapture, DesktopWaitOptions, DesktopWaitResult, XButton};
use super::automation_service::DesktopScreenshotEncoder;
use async_trait::async_trait;
use orq_api_5::api_pkg::{DesktopModifier, DesktopPoint, DesktopRect, DesktopScrollDirection, DesktopSize, DesktopWaitFor};
use rt::abort::AbortSignal;
use rt::events::Subscription;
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
        todo!()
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
        todo!()
    }
    async fn wait(&self, options: DesktopWaitOptions) -> Result<DesktopWaitResult> {
        todo!()
    }
    async fn r#move(&self, x: i64, y: i64, signal: Option<AbortSignal>) -> Result<()> {
        todo!()
    }
    async fn button(&self, button: XButton, down: bool, signal: Option<AbortSignal>) -> Result<()> {
        todo!()
    }
    async fn click(&self, x: i64, y: i64, button: XButton, count: i64, modifiers: &[DesktopModifier], signal: Option<AbortSignal>) -> Result<()> {
        todo!()
    }
    async fn drag(&self, from: DesktopPoint, to: DesktopPoint, button: XButton, _modifiers: &[DesktopModifier], signal: Option<AbortSignal>) -> Result<()> {
        todo!()
    }
    async fn scroll(
        &self,
        at: Option<DesktopPoint>,
        direction: DesktopScrollDirection,
        amount: i64,
        _modifiers: &[DesktopModifier],
        signal: Option<AbortSignal>,
    ) -> Result<()> {
        todo!()
    }
    async fn key(&self, combo: &str, repeat: i64, signal: Option<AbortSignal>) -> Result<()> {
        todo!()
    }
    async fn r#type(&self, text: &str, signal: Option<AbortSignal>) -> Result<()> {
        todo!()
    }
    async fn get_clipboard(&self) -> Result<String> {
        Ok(self.clipboard.borrow().clone())
    }
    async fn set_clipboard(&self, text: &str, signal: Option<AbortSignal>) -> Result<()> {
        todo!()
    }
    fn on_resize(&self, _listener: Rc<dyn Fn(DesktopSize)>) -> Subscription {
        Subscription::new(|| {})
    }
    async fn close(&self) -> Result<()> {
        todo!()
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
    todo!()
}
