//! Port of apps/daemon/src/desktops/automation/engine.ts
//!
//! The desktop automation engine: one X11 client per running desktop, with its own connection and the desktop's authority, that
//!
//! - captures the screen (GetImage in bands, the raw pixels with the root visual's layout: the image workers convert them to RGB),
//! - follows every change through a RawRectangles DAMAGE on the root: each DamageNotify bumps the screen sequence and stamps the
//!   16×16 blocks it covers, so waits for "idle" and "change" run on events plus one deadline timer, never by polling; a wait's
//!   region is watched at that block granularity (damage in a block the region touches counts, live and from the grid alike),
//! - injects input with XTEST only, binding a keysym the keymap lacks to a spare keycode (kept in an LRU of 8, restored when evicted
//!   or on close), and releasing whatever an input call pressed even when it fails halfway,
//! - owns and reads the CLIPBOARD selection through an unmapped InputOnly helper window.
//!
//! Input and clipboard calls run one at a time; captures and waits run alongside them. An input call's signal stops it before its
//! turn or between its steps.
use super::keys::{ComboKey, keysym, keysyms_for_text, letter_cases, parse_combo};
use super::types::{
    DesktopAutomation, DesktopAutomationError, DesktopAutomationErrorCode, DesktopAutomationTarget, DesktopCapture, DesktopWaitOptions, DesktopWaitResult,
    XButton,
};
use async_trait::async_trait;
use bytes::BytesMut;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    DESKTOP_CLIPBOARD_MAX_BYTES, DESKTOP_TYPE_MAX_CHARS, DesktopModifier, DesktopPoint, DesktopRect, DesktopScrollDirection, DesktopSize, DesktopWaitFor,
};
use orq_desktops_x11_1::desktops::automation::pixels::DesktopPixelFormat;
use orq_desktops_x11_1::desktops::x11::connection::{MAX_SERVER_MESSAGE_BYTES, X11Connection, X11ConnectionClosedError};
use orq_desktops_x11_1::desktops::x11::damage::{
    DAMAGE_EXTENSION_NAME, DAMAGE_NOTIFY, DamageRect, XFIXES_EXTENSION_NAME, damage_report_level, decode_damage_notify, encode_damage_create,
    encode_damage_destroy, encode_damage_query_version, encode_damage_subtract, encode_x_fixes_query_version,
};
use orq_desktops_x11_1::desktops::x11::protocol::{
    ANY_PROPERTY_TYPE, CreateWindowValues, KeyboardMapping, NONE, SelectionNotifyEvent, SelectionRequestEvent, SetupInfo, XEvent,
    encode_change_keyboard_mapping, encode_change_property, encode_convert_selection, encode_create_window, encode_delete_property,
    encode_selection_notify, encode_send_event, encode_set_selection_owner, event_mask, mapping_request, predefined_atom, property_mode, window_class,
};
use orq_desktops_x11_1::desktops::x11::xauth::{find_mit_cookie, parse_xauthority};
use orq_desktops_x11_1::desktops::x11::xtest::{FakeEventType, FakeInput, XTEST_EXTENSION_NAME, encode_x_test_fake_input, encode_x_test_get_version};
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::num::round_i64;
use rt::promise::after_microtasks;
use rt::time::{Timer, now_ms, set_timeout, sleep};
use rt::{Deferred, Promise, Result};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// A GetImage band's pixel bytes: the reply (with its 32-byte header) stays within the connection's cap.
const CAPTURE_BAND_BYTES: i64 = MAX_SERVER_MESSAGE_BYTES - 32;
/// Damage grid block edge, in display pixels.
const BLOCK: i64 = 16;
/// Input events between sync barriers.
const SYNC_EVERY: i64 = 50;
const CLICK_INTERVAL_MS: i64 = 60;
const DRAG_STEPS: i64 = 10;
const DRAG_STEP_MS: i64 = 20;
/// The spare keycodes voxl binds keysyms it lacks onto (voxl `src/input.rs` `SAFE_SCRATCH`, 0.3.4). The engine binds its own outside
/// them while it can, so the two never rebind each other's keycode while a viewer types through voxl and an agent types here.
const VOXL_SCRATCH_KEYCODES: &[u8] = &[
    92, 109, 120, 126, 138, 147, 149, 153, 154, 155, 156, 157, 159, 161, 162, 165, 168, 170, 178, 183, 184, 185, 186, 203, 204, 205, 206, 207, 208, 210, 211,
    213, 219, 220, 221, 222, 223, 224, 226, 227, 228, 229, 230, 231, 234, 235, 244, 245, 246, 247, 248, 249, 250, 251, 253, 254, 255,
];
/// Keysyms bound to spare keycodes at once.
const TEMP_BINDINGS: usize = 8;
const CLIPBOARD_TIMEOUT_MS: i64 = 2_000;
/// `close()` gives up on a server that does not answer its clean-up and drops the connection.
const CLOSE_TIMEOUT_MS: i64 = 5_000;
const TRUE_COLOR: u8 = 4;
const DIRECT_COLOR: u8 = 5;

/// `MODIFIER_KEYSYMS[modifier]`.
fn modifier_keysyms(modifier: DesktopModifier) -> &'static [u32] {
    match modifier {
        DesktopModifier::Shift => &[keysym::SHIFT_L, keysym::SHIFT_R],
        DesktopModifier::Ctrl => &[keysym::CONTROL_L, keysym::CONTROL_R],
        DesktopModifier::Alt => &[keysym::ALT_L, keysym::ALT_R, keysym::META_L, keysym::META_R],
        DesktopModifier::Super => &[keysym::SUPER_L, keysym::SUPER_R],
    }
}

/// The atoms the engine interns, in request order.
const ATOM_NAMES: [&str; 7] = ["CLIPBOARD", "UTF8_STRING", "TARGETS", "TEXT", "INCR", "_ORQUESTER_SELECTION", "_ORQUESTER_TIMESTAMP"];

/// The interned [`ATOM_NAMES`].
#[derive(Clone, Copy)]
struct Atoms {
    clipboard: u32,
    utf8_string: u32,
    targets: u32,
    text: u32,
    incr: u32,
    selection: u32,
    timestamp: u32,
}

/// Open an engine on a target's display. As an `OpenDesktopAutomation`: `Rc::new(|target| Box::pin(open_desktop_automation(target)))`.
/// A `DesktopAutomationError` (`DESKTOP_NOT_RUNNING`) when the connection drops meanwhile; other failures pass through.
pub async fn open_desktop_automation(target: DesktopAutomationTarget) -> rt::Result<Rc<dyn DesktopAutomation>> {
    let auth = find_mit_cookie(&parse_xauthority(&(target.read_authority)().await?)?, target.display);
    let stream = (target.connect)().await.map_err(not_running)?;
    let conn = X11Connection::handshake(stream, auth.as_ref(), None).await.map_err(not_running)?;
    match Engine::open(conn.clone()).await {
        Ok(engine) => Ok(Rc::new(X11DesktopAutomation(engine))),
        Err(error) => {
            conn.close();
            Err(not_running(error))
        }
    }
}

fn refusal(code: DesktopAutomationErrorCode, message: impl Into<String>) -> rt::Error {
    DesktopAutomationError::new(code, message).into()
}
fn invalid(message: impl Into<String>) -> rt::Error {
    refusal(DesktopAutomationErrorCode::InvalidArgument, message)
}
fn no_clipboard(message: impl Into<String>) -> rt::Error {
    refusal(DesktopAutomationErrorCode::ClipboardUnavailable, message)
}

/// A dropped connection is the desktop going away; anything else is passed on.
fn not_running(error: rt::Error) -> rt::Error {
    if error.is::<X11ConnectionClosedError>() {
        return refusal(DesktopAutomationErrorCode::DesktopNotRunning, "The desktop's X display is not reachable.");
    }
    error
}

fn throw_if_aborted(signal: Option<&AbortSignal>) -> Result<()> {
    signal.map_or(Ok(()), AbortSignal::throw_if_aborted)
}

struct Keyboard {
    min_keycode: u8,
    max_keycode: u8,
    mapping: KeyboardMapping,
    /// Shift, Lock, Control, Mod1…Mod5: the keycodes that set each.
    modifiers: Vec<Vec<u8>>,
}
impl Keyboard {
    fn keysyms_of(&self, keycode: u8) -> &[u32] {
        let per_keycode = usize::from(self.mapping.keysyms_per_keycode);
        let keysyms = &self.mapping.keysyms;
        let start = (usize::from(keycode.saturating_sub(self.min_keycode)) * per_keycode).min(keysyms.len());
        &keysyms[start..(start + per_keycode).min(keysyms.len())]
    }

    /// The keycode producing `keysym` unshifted, else shifted (group 1 only), or `None`.
    fn find_keycode(&self, keysym: u32) -> Option<KeyPosition> {
        if keysym == 0 {
            return None;
        }
        for shift in [false, true] {
            for keycode in self.min_keycode..=self.max_keycode {
                let syms = self.keysyms_of(keycode);
                let mut first = syms.first().copied().unwrap_or(0);
                let mut second = syms.get(1).copied().unwrap_or(0);
                // Core rule: a letter listed alone is lower case unshifted and upper case shifted; any other keysym listed alone is
                // the same at both levels.
                if second == 0 {
                    (first, second) = letter_cases(first).map_or((first, first), |cases| (cases.lower, cases.upper));
                }
                if (if shift { second } else { first }) == keysym {
                    return Some(KeyPosition { keycode, shift });
                }
            }
        }
        None
    }

    /// A modifier's key: one in the modifier map carrying the modifier's keysym, else any key with it.
    fn modifier_keycode(&self, modifier: DesktopModifier) -> Result<u8> {
        let wanted = modifier_keysyms(modifier);
        for keycode in self.modifiers.iter().flatten() {
            if self.keysyms_of(*keycode).iter().any(|keysym| wanted.contains(keysym)) {
                return Ok(*keycode);
            }
        }
        for keysym in wanted {
            if let Some(found) = self.find_keycode(*keysym).filter(|found| !found.shift) {
                return Ok(found.keycode);
            }
        }
        Err(invalid(format!("The desktop's keyboard has no {modifier} key")))
    }
}

/// A key, and whether Shift is needed around it.
#[derive(Clone, Copy)]
struct KeyPosition {
    keycode: u8,
    shift: bool,
}

/// One running `wait`.
struct Waiter {
    /// Display pixels (watched by the 16×16 blocks it touches), or `None` for the whole screen.
    region: Option<DesktopRect>,
    /// What it waits for; damage only marks an idle wait as changed.
    until: WaitUntil,
    changed: Cell<bool>,
    start: i64,
    timer: RefCell<Option<Timer>>,
    abort: Option<AbortSignal>,
    abort_listener: Cell<Option<u64>>,
    done: Deferred<Result<DesktopWaitResult>>,
}
enum WaitUntil {
    /// A change after this sequence.
    Change { since: i64 },
    Idle { idle_ms: i64, not_before: i64, deadline: i64 },
}

struct OwnedClipboard {
    text: String,
    /// The server time the selection was acquired at.
    time: u32,
}

/// The `ConvertSelection` the engine waits on.
struct SelectionWaiter {
    target: u32,
    /// The request's own timestamp tells its answer from a late one to an earlier request.
    time: u32,
    timer: Timer,
    done: Deferred<Result<SelectionNotifyEvent>>,
}

/// The root visual's pixel layout; refused (`DESKTOP_UNSUPPORTED_VISUAL`) unless 24/32-bit TrueColor at 32 bits per pixel.
fn pixel_format(setup: &SetupInfo) -> Result<DesktopPixelFormat> {
    let screen = setup.screens.first();
    let depth = screen.map_or(0, |screen| screen.root_depth);
    let bits_per_pixel = setup.pixmap_formats.iter().find(|format| format.depth == depth).map(|format| format.bits_per_pixel);
    let visual = screen.and_then(|screen| screen.root_visual.as_ref()).filter(|visual| matches!(visual.class, TRUE_COLOR | DIRECT_COLOR));
    match visual {
        Some(visual) if matches!(depth, 24 | 32) && bits_per_pixel == Some(32) => {
            Ok(DesktopPixelFormat { byte_order: setup.image_byte_order, red_mask: visual.red_mask, green_mask: visual.green_mask, blue_mask: visual.blue_mask })
        }
        _ => {
            let bits = bits_per_pixel.map_or("?".into(), |bits| bits.to_string());
            let message = format!("The display's visual (depth {depth}, {bits} bits per pixel) cannot be captured; only 24/32-bit TrueColor is supported.");
            Err(refusal(DesktopAutomationErrorCode::DesktopUnsupportedVisual, message))
        }
    }
}

#[derive(Clone, Copy)]
struct BlockRange {
    x0: i64,
    x1: i64,
    y0: i64,
    y1: i64,
}
impl BlockRange {
    fn overlaps(self, other: Self) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1 && self.y0 < other.y1 && other.y0 < self.y1
    }
}

/// Per 16×16 block: when it last changed (`now_ms`), and the screen sequence then.
#[derive(Default)]
struct DamageGrid {
    columns: i64,
    rows: i64,
    time: Vec<i64>,
    seq: Vec<i64>,
}
impl DamageGrid {
    fn new(display: DesktopSize, now: i64, sequence: i64) -> Self {
        let (columns, rows) = (blocks_up(display.width), blocks_up(display.height));
        let count = (columns * rows) as usize;
        Self { columns, rows, time: vec![now; count], seq: vec![sequence; count] }
    }

    /// The grid blocks a rectangle covers (clipped to the screen), as column/row ranges.
    fn blocks(&self, rect: Option<&DamageRect>) -> BlockRange {
        let Some(rect) = rect else { return BlockRange { x0: 0, x1: self.columns, y0: 0, y1: self.rows } };
        BlockRange {
            x0: rect.x.div_euclid(BLOCK).max(0),
            x1: blocks_up(rect.x + rect.width).min(self.columns),
            y0: rect.y.div_euclid(BLOCK).max(0),
            y1: blocks_up(rect.y + rect.height).min(self.rows),
        }
    }

    /// The covered blocks' indices.
    fn cells(&self, range: BlockRange) -> impl Iterator<Item = usize> + use<> {
        let columns = self.columns;
        (range.y0..range.y1).flat_map(move |y| (range.x0..range.x1).map(move |x| (y * columns + x) as usize))
    }

    /// The latest of a region's `values`; `i64::MIN` for a region that has no block.
    fn latest(&self, values: &[i64], region: Option<&DesktopRect>) -> i64 {
        self.cells(self.blocks(region)).filter_map(|at| values.get(at)).copied().max().unwrap_or(i64::MIN)
    }

    fn stamp(&mut self, range: BlockRange, now: i64, sequence: i64) {
        for at in self.cells(range) {
            self.time[at] = now;
            self.seq[at] = sequence;
        }
    }
}
/// `Math.ceil(pixels / BLOCK)`.
fn blocks_up(pixels: i64) -> i64 {
    -(-pixels).div_euclid(BLOCK)
}

/// STRING is Latin-1: code points past U+00FF become "?".
fn latin1(text: &str) -> Vec<u8> {
    text.chars().map(|char| u8::try_from(char).unwrap_or(b'?')).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    Key(u8),
    Button(u8),
}

/// The XTEST events of one input call: each is sent without its own round trip, a sync barrier follows every [`SYNC_EVERY`], and
/// `flush()` reports the first X error among them. It remembers what is pressed so the call can release it when it fails. Once
/// `signal` aborts, every press and motion throws its reason; releases still go out.
struct InputBatch {
    conn: Rc<X11Connection>,
    xtest: u8,
    signal: Option<AbortSignal>,
    /// Keys and buttons pressed and not yet released, in press order.
    pressed: RefCell<Vec<Held>>,
    sent: Cell<i64>,
    posts: RefCell<Vec<Promise<Result<()>>>>,
}
impl InputBatch {
    fn new(conn: Rc<X11Connection>, xtest: u8, signal: Option<AbortSignal>) -> Self {
        Self { conn, xtest, signal, pressed: RefCell::default(), sent: Cell::new(0), posts: RefCell::default() }
    }

    async fn key(&self, keycode: u8, down: bool) -> Result<()> {
        if down {
            throw_if_aborted(self.signal.as_ref())?;
        }
        self.track(Held::Key(keycode), down);
        self.fake(FakeInput::new(if down { FakeEventType::KeyPress } else { FakeEventType::KeyRelease }, keycode)).await
    }

    async fn button(&self, button: u8, down: bool) -> Result<()> {
        if down {
            throw_if_aborted(self.signal.as_ref())?;
        }
        self.track(Held::Button(button), down);
        self.fake(FakeInput::new(if down { FakeEventType::ButtonPress } else { FakeEventType::ButtonRelease }, button)).await
    }

    async fn motion(&self, point: DesktopPoint) -> Result<()> {
        throw_if_aborted(self.signal.as_ref())?;
        self.fake(FakeInput::motion(self.conn.root(), point.x, point.y)).await
    }

    /// Forget a press the call means to leave held (mouse_down).
    fn keep(&self, held: Held) {
        self.track(held, false);
    }

    /// Release everything still pressed, last pressed first.
    async fn release_all(&self) -> Result<()> {
        let pressed = self.pressed.borrow().clone();
        for held in pressed.into_iter().rev() {
            match held {
                Held::Key(code) => self.key(code, false).await?,
                Held::Button(code) => self.button(code, false).await?,
            }
        }
        Ok(())
    }

    /// A sync barrier; throws the first error any event since the last one caused.
    async fn flush(&self) -> Result<()> {
        let posts = self.posts.take();
        self.conn.sync().await?;
        let mut first = Ok(());
        for post in posts {
            let result = post.await;
            first = first.and(result);
        }
        first
    }

    fn track(&self, held: Held, down: bool) {
        let mut pressed = self.pressed.borrow_mut();
        if down {
            pressed.push(held);
        } else if let Some(at) = pressed.iter().rposition(|other| *other == held) {
            pressed.remove(at);
        }
    }

    async fn fake(&self, input: FakeInput) -> Result<()> {
        let posted = self.conn.post(encode_x_test_fake_input(self.xtest, &input)?);
        self.posts.borrow_mut().push(posted);
        self.sent.set(self.sent.get() + 1);
        if self.sent.get() % SYNC_EVERY == 0 {
            self.flush().await?;
        }
        Ok(())
    }
}

/// The engine as its users hold it: an input or clipboard call that started runs to its end whether or not its future is kept.
struct X11DesktopAutomation(Rc<Engine>);

struct Engine {
    conn: Rc<X11Connection>,
    xtest: u8,
    damage_opcode: u8,
    damage_first_event: u8,
    atoms: Atoms,

    display: Cell<DesktopSize>,
    sequence: Cell<i64>,
    grid: RefCell<DamageGrid>,
    subtract_queued: Cell<bool>,
    waiters: RefCell<Vec<Rc<Waiter>>>,
    resized: Emitter<DesktopSize>,
    pixel_format: Cell<Option<DesktopPixelFormat>>,

    keyboard_cache: RefCell<Option<Rc<Keyboard>>>,
    /// Bumped on every MappingNotify: a mapping read before it is stale.
    mapping_generation: Cell<i64>,
    /// Keysym → the spare keycode it is bound to, least recently used first.
    bindings: RefCell<IndexMap<u32, u8>>,
    /// Buttons left down by `button(b, true)`.
    held_buttons: RefCell<IndexSet<u8>>,

    clipboard: RefCell<Option<OwnedClipboard>>,
    timestamp_waiters: RefCell<VecDeque<Deferred<Result<u32>>>>,
    selection_waiter: RefCell<Option<SelectionWaiter>>,

    /// Settles once every input and clipboard call queued so far has ended.
    chain: RefCell<Promise<()>>,
    closing: RefCell<Option<Promise<()>>>,
    dropped: Cell<bool>,
    damage: Cell<u32>,
    helper: Cell<u32>,
    /// The connection's listeners: they hold the engine until the connection has closed.
    listeners: RefCell<Vec<Subscription>>,
}

impl Engine {
    /// Negotiate the extensions, create the helper window and the damage, and read the screen size.
    async fn open(conn: Rc<X11Connection>) -> Result<Rc<Self>> {
        let extensions = [XTEST_EXTENSION_NAME, DAMAGE_EXTENSION_NAME, XFIXES_EXTENSION_NAME].map(|name| conn.query_extension(name));
        let [xtest, damage, xfixes] = extensions;
        let (xtest, damage, xfixes) = (xtest.await?, damage.await?, xfixes.await?);
        if !xtest.present {
            return Err(rt::Error::new("The X server has no XTEST extension, so input cannot be sent to the desktop."));
        }
        if !damage.present || !xfixes.present {
            return Err(rt::Error::new("The X server has no DAMAGE/XFIXES extension, so screen changes cannot be followed."));
        }
        conn.request(encode_x_test_get_version(xtest.major_opcode, None)).await?;
        // DAMAGE needs the client's XFIXES version first.
        conn.request(encode_x_fixes_query_version(xfixes.major_opcode, None)).await?;
        conn.request(encode_damage_query_version(damage.major_opcode, None)).await?;
        let [clipboard, utf8_string, targets, text, incr, selection, timestamp] = ATOM_NAMES.map(|name| conn.intern_atom(name, false));
        let atoms = Atoms {
            clipboard: clipboard.await?,
            utf8_string: utf8_string.await?,
            targets: targets.await?,
            text: text.await?,
            incr: incr.await?,
            selection: selection.await?,
            timestamp: timestamp.await?,
        };
        let display = conn.setup.screens.first().map(|screen| DesktopSize { width: screen.width, height: screen.height }).unwrap_or_default();
        let engine = Rc::new(Self {
            conn: conn.clone(),
            xtest: xtest.major_opcode,
            damage_opcode: damage.major_opcode,
            damage_first_event: damage.first_event,
            atoms,
            display: Cell::new(display),
            sequence: Cell::new(0),
            grid: RefCell::default(),
            subtract_queued: Cell::new(false),
            waiters: RefCell::default(),
            resized: Emitter::new(),
            pixel_format: Cell::new(None),
            keyboard_cache: RefCell::default(),
            mapping_generation: Cell::new(0),
            bindings: RefCell::default(),
            held_buttons: RefCell::default(),
            clipboard: RefCell::default(),
            timestamp_waiters: RefCell::default(),
            selection_waiter: RefCell::default(),
            chain: RefCell::new(Promise::resolved(())),
            closing: RefCell::default(),
            dropped: Cell::new(false),
            damage: Cell::new(0),
            helper: Cell::new(0),
            listeners: RefCell::default(),
        });
        // Listening (events, close) starts before the damage exists, so no notification is missed.
        let (on_event, on_close) = (engine.clone(), engine.clone());
        *engine.listeners.borrow_mut() = vec![conn.events.event.on(move |event| on_event.on_event(event)), conn.events.close.on(move |_| on_close.on_dropped())];
        engine.initialize().await?;
        Ok(engine)
    }

    async fn initialize(&self) -> Result<()> {
        let conn = &self.conn;
        self.helper.set(conn.allocate_id()?);
        let unmapped = DesktopRect { x: -1, y: -1, width: 1, height: 1 };
        let values = CreateWindowValues { event_mask: Some(event_mask::PROPERTY_CHANGE), ..Default::default() };
        conn.request_void(encode_create_window(self.helper.get(), conn.root(), &unmapped, window_class::INPUT_ONLY, &values)?).await?;
        conn.select_input(conn.root(), event_mask::STRUCTURE_NOTIFY).await?;
        let geometry = conn.get_geometry(conn.root()).await?;
        self.display.set(DesktopSize { width: geometry.width, height: geometry.height });
        self.reset_grid();
        self.damage.set(conn.allocate_id()?);
        conn.request_void(encode_damage_create(self.damage_opcode, self.damage.get(), conn.root(), damage_report_level::RAW_RECTANGLES)).await
    }

    fn closed(&self) -> bool {
        self.dropped.get() || self.closing.borrow().is_some()
    }

    async fn pointer(&self) -> Result<DesktopPoint> {
        self.assert_open()?;
        let reply = self.conn.query_pointer(self.conn.root()).await.map_err(not_running)?;
        Ok(DesktopPoint { x: reply.root_x, y: reply.root_y })
    }

    // Capture

    async fn capture(&self, region: Option<DesktopRect>) -> Result<DesktopCapture> {
        self.assert_open()?;
        let format = match self.pixel_format.get() {
            Some(format) => format,
            None => pixel_format(&self.conn.setup)?,
        };
        self.pixel_format.set(Some(format));
        let display = self.display.get();
        let rect = self.clip(region.unwrap_or(DesktopRect { x: 0, y: 0, width: display.width, height: display.height }))?;
        self.read_screen(rect, format, display, self.sequence.get()).await.map_err(not_running)
    }

    async fn read_screen(&self, rect: DesktopRect, format: DesktopPixelFormat, display: DesktopSize, seq: i64) -> Result<DesktopCapture> {
        let conn = &self.conn;
        let stride = rect.width * 4;
        let mut pixels = BytesMut::with_capacity((rect.height * stride) as usize);
        let band_rows = (CAPTURE_BAND_BYTES / stride).max(1);
        let depth = conn.setup.screens.first().map_or(0, |screen| screen.root_depth);
        let mut row = 0;
        while row < rect.height {
            let rows = band_rows.min(rect.height - row);
            let reply = conn.get_image(conn.root(), &DesktopRect { x: rect.x, y: rect.y + row, width: rect.width, height: rows }).await?;
            match reply.data.get(..(rows * stride) as usize) {
                Some(band) if reply.depth == depth => pixels.extend_from_slice(band),
                _ => return Err(rt::Error::new(format!("GetImage answered depth {} with {} bytes for {}×{rows}", reply.depth, reply.data.len(), rect.width))),
            }
            row += band_rows;
        }
        let pointer = conn.query_pointer(conn.root()).await?;
        Ok(DesktopCapture {
            width: rect.width,
            height: rect.height,
            origin: DesktopPoint { x: rect.x, y: rect.y },
            pixels: pixels.freeze(),
            format,
            seq,
            display,
            cursor: DesktopPoint { x: pointer.root_x, y: pointer.root_y },
        })
    }

    // Damage and waits

    fn wait(self: &Rc<Self>, options: DesktopWaitOptions) -> Result<Promise<Result<DesktopWaitResult>>> {
        self.assert_open()?;
        let DesktopWaitOptions { r#for, idle_ms, not_before, since, region, timeout_ms, signal } = options;
        throw_if_aborted(signal.as_ref())?;
        if timeout_ms < 0 {
            return Err(invalid("timeoutMs must be a non-negative number"));
        }
        if r#for == DesktopWaitFor::Idle && idle_ms < 0 {
            return Err(invalid("idleMs must be a non-negative number"));
        }
        let region = region.map(|region| self.clip(region)).transpose()?;
        let start = now_ms();
        let until = match r#for {
            DesktopWaitFor::Change => WaitUntil::Change { since: since.unwrap_or(self.sequence.get()) },
            // Stillness before `not_before` (default: now) does not count.
            DesktopWaitFor::Idle => WaitUntil::Idle { idle_ms, not_before: not_before.unwrap_or(start), deadline: start.saturating_add(timeout_ms) },
        };
        let waiter = Rc::new(Waiter {
            region,
            until,
            changed: Cell::new(false),
            start,
            timer: RefCell::default(),
            abort: signal,
            abort_listener: Cell::new(None),
            done: Deferred::new(),
        });
        let result = waiter.done.promise();
        match waiter.until {
            WaitUntil::Change { since } => {
                let seen = {
                    let grid = self.grid.borrow();
                    grid.latest(&grid.seq, region.as_ref())
                };
                if seen > since {
                    waiter.changed.set(true);
                    self.finish_wait(&waiter, false);
                    return Ok(result);
                }
                let (this, late) = (self.clone(), waiter.clone());
                *waiter.timer.borrow_mut() = Some(set_timeout(timeout_ms, move || this.finish_wait(&late, true)));
            }
            WaitUntil::Idle { .. } => {
                self.check_idle(&waiter);
                if waiter.done.is_settled() {
                    return Ok(result);
                }
            }
        }
        self.waiters.borrow_mut().push(waiter.clone());
        if let Some(signal) = &waiter.abort {
            let (this, aborted) = (self.clone(), waiter.clone());
            waiter.abort_listener.set(Some(signal.on_abort(move |reason| this.fail_wait(&aborted, reason.clone()))));
        }
        Ok(result)
    }

    /// The one timer of an idle wait re-checks the region's last change when the idle period (or the timeout) would be over, and
    /// re-arms if it moved.
    fn check_idle(self: &Rc<Self>, waiter: &Rc<Waiter>) {
        let WaitUntil::Idle { idle_ms, not_before, deadline } = waiter.until else { return };
        *waiter.timer.borrow_mut() = None;
        let now = now_ms();
        let last_change = {
            let grid = self.grid.borrow();
            grid.latest(&grid.time, waiter.region.as_ref())
        };
        let idle_at = last_change.max(not_before).saturating_add(idle_ms);
        if idle_at <= now {
            return self.finish_wait(waiter, false);
        }
        if deadline <= now {
            return self.finish_wait(waiter, true);
        }
        let (this, again) = (self.clone(), waiter.clone());
        *waiter.timer.borrow_mut() = Some(set_timeout(idle_at.min(deadline) - now, move || this.check_idle(&again)));
    }

    fn end_wait(&self, waiter: &Rc<Waiter>) {
        if let Some(timer) = waiter.timer.take() {
            timer.clear();
        }
        self.waiters.borrow_mut().retain(|other| !Rc::ptr_eq(other, waiter));
        if let (Some(signal), Some(listener)) = (&waiter.abort, waiter.abort_listener.take()) {
            signal.off(listener);
        }
    }
    fn finish_wait(&self, waiter: &Rc<Waiter>, timed_out: bool) {
        self.end_wait(waiter);
        let waited_ms = now_ms() - waiter.start;
        waiter.done.resolve(Ok(DesktopWaitResult { changed: waiter.changed.get(), timed_out, seq: self.sequence.get(), waited_ms }));
    }
    fn fail_wait(&self, waiter: &Rc<Waiter>, error: rt::Error) {
        self.end_wait(waiter);
        waiter.done.reject(error);
    }
    fn fail_waits(&self, error: &rt::Error) {
        let waiters = self.waiters.borrow().clone();
        for waiter in &waiters {
            self.fail_wait(waiter, error.clone());
        }
    }
    /// Damage (or a resize) touched the wait's region; the new screen sequence is set.
    fn wait_changed(&self, waiter: &Rc<Waiter>) {
        match waiter.until {
            WaitUntil::Change { since } if self.sequence.get() <= since => {}
            WaitUntil::Change { .. } => {
                waiter.changed.set(true);
                self.finish_wait(waiter, false);
            }
            WaitUntil::Idle { .. } => waiter.changed.set(true),
        }
    }

    fn reset_grid(&self) {
        *self.grid.borrow_mut() = DamageGrid::new(self.display.get(), now_ms(), self.sequence.get());
    }

    fn on_damage(self: &Rc<Self>, area: &DamageRect) {
        // A closing engine's sequence stays where it was (the service numbers the next engine after it).
        if self.closed() {
            return;
        }
        self.sequence.set(self.sequence.get() + 1);
        // By blocks, as the grid the waits start from records it: a region sees damage in any 16×16 block it touches, so a live wait
        // and one answered from the grid agree at the region's edges.
        let touched: Vec<_> = {
            let mut grid = self.grid.borrow_mut();
            let damaged = grid.blocks(Some(area));
            grid.stamp(damaged, now_ms(), self.sequence.get());
            let touches = |waiter: &&Rc<Waiter>| waiter.region.is_none_or(|region| grid.blocks(Some(&region)).overlaps(damaged));
            self.waiters.borrow().iter().filter(touches).cloned().collect()
        };
        for waiter in &touched {
            self.wait_changed(waiter);
        }
        // One DamageSubtract per batch of notifications keeps the server's damage region small.
        if self.subtract_queued.replace(true) {
            return;
        }
        let this = self.clone();
        rt::spawn(async move {
            rt::promise::tick().await;
            this.subtract_queued.set(false);
            if !this.closed() {
                this.conn.request_void(encode_damage_subtract(this.damage_opcode, this.damage.get(), NONE, NONE)).detach();
            }
        })
        .detach();
    }

    fn on_root_resize(&self, size: DesktopSize) {
        if self.closed() || size == self.display.get() {
            return;
        }
        self.display.set(size);
        self.sequence.set(self.sequence.get() + 1);
        self.reset_grid();
        let waiters = self.waiters.borrow().clone();
        for waiter in &waiters {
            self.wait_changed(waiter);
        }
        self.resized.emit(&size);
    }

    // Input

    async fn r#move(self: &Rc<Self>, x: i64, y: i64, signal: Option<AbortSignal>) -> Result<()> {
        let point = self.point(x, y)?;
        self.input(signal, move |_, io| async move { io.motion(point).await })?.await
    }

    async fn button(self: &Rc<Self>, button: XButton, down: bool, signal: Option<AbortSignal>) -> Result<()> {
        assert_button(button)?;
        self.input(signal, move |engine, io| async move {
            io.button(button, down).await?;
            if down {
                // Left down on purpose (mouse_down): released by a later button(b, false) or on close.
                io.keep(Held::Button(button));
                engine.held_buttons.borrow_mut().insert(button);
            } else {
                engine.held_buttons.borrow_mut().shift_remove(&button);
            }
            Ok(())
        })?
        .await
    }

    async fn click(self: &Rc<Self>, at: DesktopPoint, button: XButton, count: i64, modifiers: &[DesktopModifier], signal: Option<AbortSignal>) -> Result<()> {
        let point = self.point(at.x, at.y)?;
        assert_button(button)?;
        if !(1..=3).contains(&count) {
            return Err(invalid("count must be 1–3"));
        }
        let modifiers = modifiers.to_vec();
        self.input(signal, move |engine, io| async move {
            io.motion(point).await?;
            let held = engine.press_modifiers(&io, &modifiers).await?;
            for i in 0..count {
                if i > 0 {
                    io.flush().await?;
                    sleep(CLICK_INTERVAL_MS).await;
                }
                io.button(button, true).await?;
                io.button(button, false).await?;
            }
            release_keys(&io, &held).await
        })?
        .await
    }

    async fn drag(self: &Rc<Self>, from: DesktopPoint, to: DesktopPoint, button: XButton, modifiers: &[DesktopModifier], signal: Option<AbortSignal>) -> Result<()> {
        let start = self.point(from.x, from.y)?;
        let end = self.point(to.x, to.y)?;
        assert_button(button)?;
        let modifiers = modifiers.to_vec();
        self.input(signal, move |engine, io| async move {
            io.motion(start).await?;
            let held = engine.press_modifiers(&io, &modifiers).await?;
            io.button(button, true).await?;
            let between = |start: i64, end: i64, step: i64| round_i64(start as f64 + ((end - start) * step) as f64 / DRAG_STEPS as f64);
            for step in 1..=DRAG_STEPS {
                io.flush().await?;
                sleep(DRAG_STEP_MS).await;
                io.motion(DesktopPoint { x: between(start.x, end.x, step), y: between(start.y, end.y, step) }).await?;
            }
            io.button(button, false).await?;
            release_keys(&io, &held).await
        })?
        .await
    }

    async fn scroll(
        self: &Rc<Self>,
        at: Option<DesktopPoint>,
        direction: DesktopScrollDirection,
        amount: i64,
        modifiers: &[DesktopModifier],
        signal: Option<AbortSignal>,
    ) -> Result<()> {
        let point = at.map(|at| self.point(at.x, at.y)).transpose()?;
        let wheel = match direction {
            DesktopScrollDirection::Up => 4,
            DesktopScrollDirection::Down => 5,
            DesktopScrollDirection::Left => 6,
            DesktopScrollDirection::Right => 7,
        };
        if !(1..=50).contains(&amount) {
            return Err(invalid("amount must be 1–50"));
        }
        let modifiers = modifiers.to_vec();
        self.input(signal, move |engine, io| async move {
            if let Some(point) = point {
                io.motion(point).await?;
            }
            let held = engine.press_modifiers(&io, &modifiers).await?;
            for _ in 0..amount {
                io.button(wheel, true).await?;
                io.button(wheel, false).await?;
            }
            release_keys(&io, &held).await
        })?
        .await
    }

    async fn key(self: &Rc<Self>, combo: &str, repeat: i64, signal: Option<AbortSignal>) -> Result<()> {
        if !(1..=20).contains(&repeat) {
            return Err(invalid("repeat must be 1–20"));
        }
        let keys = parse_combo(combo)?;
        self.input(signal, move |engine, io| async move {
            let mut resolved = Vec::new();
            for key in &keys {
                resolved.push(engine.combo_keycode(&io, *key).await?);
            }
            // A key only reachable shifted gets Shift around it, unless the combo holds Shift already.
            let combo_shift = keys.iter().any(|key| match key {
                ComboKey::Modifier { modifier } => *modifier == DesktopModifier::Shift,
                ComboKey::Keysym { keysym } => modifier_keysyms(DesktopModifier::Shift).contains(keysym),
            });
            let shifted = resolved.iter().any(|key| key.shift) && !combo_shift;
            let shift = if shifted { Some(engine.keyboard().await?.modifier_keycode(DesktopModifier::Shift)?) } else { None };
            for _ in 0..repeat {
                let mut pressed = Vec::new();
                for key in &resolved {
                    if let Some(shift) = shift.filter(|_| key.shift) {
                        io.key(shift, true).await?;
                        pressed.push(shift);
                    }
                    io.key(key.keycode, true).await?;
                    pressed.push(key.keycode);
                }
                release_keys(&io, &pressed).await?;
            }
            Ok(())
        })?
        .await
    }

    async fn r#type(self: &Rc<Self>, text: &str, signal: Option<AbortSignal>) -> Result<()> {
        if text.chars().count() > DESKTOP_TYPE_MAX_CHARS {
            return Err(invalid(format!("The text is longer than {DESKTOP_TYPE_MAX_CHARS} characters")));
        }
        let keysyms = keysyms_for_text(text)?;
        self.input(signal, move |engine, io| async move {
            for keysym in keysyms {
                // close() lets a long text stop between characters (and so does the signal: io's presses check it).
                engine.assert_open()?;
                let KeyPosition { keycode, shift } = engine.keycode_for(&io, keysym).await?;
                let shift_key = if shift { Some(engine.keyboard().await?.modifier_keycode(DesktopModifier::Shift)?) } else { None };
                if let Some(shift_key) = shift_key {
                    io.key(shift_key, true).await?;
                }
                io.key(keycode, true).await?;
                io.key(keycode, false).await?;
                if let Some(shift_key) = shift_key {
                    io.key(shift_key, false).await?;
                }
            }
            Ok(())
        })?
        .await
    }

    /// Run one input call alone, ending with a sync barrier. Whatever it pressed and did not release (it failed halfway, or `signal`
    /// aborted it) is released first; its own error wins over one from that clean-up. A call whose signal aborted while it waited its
    /// turn never starts.
    fn input<F: Future<Output = Result<()>>>(
        self: &Rc<Self>,
        signal: Option<AbortSignal>,
        job: impl FnOnce(Rc<Self>, Rc<InputBatch>) -> F + 'static,
    ) -> Result<Promise<Result<()>>> {
        self.assert_open()?;
        throw_if_aborted(signal.as_ref())?;
        let this = self.clone();
        Ok(self.exclusive(async move {
            this.assert_open()?;
            throw_if_aborted(signal.as_ref())?;
            let io = Rc::new(InputBatch::new(this.conn.clone(), this.xtest, signal));
            let done = job(this, io.clone()).await;
            let cleaned = async {
                io.release_all().await?;
                io.flush().await
            };
            let cleaned = cleaned.await;
            done.and(cleaned).map_err(not_running)
        }))
    }

    async fn press_modifiers(&self, io: &InputBatch, modifiers: &[DesktopModifier]) -> Result<Vec<u8>> {
        if modifiers.is_empty() {
            return Ok(vec![]);
        }
        let keyboard = self.keyboard().await?;
        let keycodes: Vec<u8> = modifiers.iter().map(|modifier| keyboard.modifier_keycode(*modifier)).collect::<Result<_>>()?;
        for keycode in &keycodes {
            io.key(*keycode, true).await?;
        }
        Ok(keycodes)
    }

    async fn combo_keycode(&self, io: &InputBatch, key: ComboKey) -> Result<KeyPosition> {
        match key {
            ComboKey::Keysym { keysym } => self.keycode_for(io, keysym).await,
            ComboKey::Modifier { modifier } => Ok(KeyPosition { keycode: self.keyboard().await?.modifier_keycode(modifier)?, shift: false }),
        }
    }

    /// The keyboard and modifier mappings, read once and again after a MappingNotify.
    async fn keyboard(&self) -> Result<Rc<Keyboard>> {
        let cached = self.keyboard_cache.borrow().clone();
        if let Some(cached) = cached {
            return Ok(cached);
        }
        let generation = self.mapping_generation.get();
        let (mapping, modifiers) = (self.conn.get_keyboard_mapping(), self.conn.get_modifier_mapping());
        let (mapping, modifiers) = (mapping.await?, modifiers.await?);
        let setup = &self.conn.setup;
        let keyboard = Rc::new(Keyboard { min_keycode: setup.min_keycode, max_keycode: setup.max_keycode, mapping, modifiers });
        // A binding someone else has since replaced is no longer ours to restore.
        self.bindings.borrow_mut().retain(|keysym, keycode| keyboard.keysyms_of(*keycode).first() == Some(keysym));
        if generation == self.mapping_generation.get() {
            *self.keyboard_cache.borrow_mut() = Some(keyboard.clone());
        }
        Ok(keyboard)
    }

    /// The keycode for a keysym. One the keymap lacks is bound to a spare keycode (one with no keysyms); the binding stays in a small
    /// LRU so the clients reading the key events see it, and is restored when evicted or when the engine closes.
    async fn keycode_for(&self, io: &InputBatch, keysym: u32) -> Result<KeyPosition> {
        let keyboard = self.keyboard().await?;
        if let Some(found) = keyboard.find_keycode(keysym) {
            let mut bindings = self.bindings.borrow_mut();
            if let Some(bound) = bindings.shift_remove(&keysym) {
                bindings.insert(keysym, bound);
            }
            return Ok(found);
        }
        let evicted = {
            let mut bindings = self.bindings.borrow_mut();
            if bindings.len() >= TEMP_BINDINGS { bindings.shift_remove_index(0) } else { None }
        };
        let keycode = match evicted {
            Some((_, reused)) => {
                // The call may have just pressed the evicted keysym: let the server take those events first.
                io.flush().await?;
                Some(reused)
            }
            None => self.spare_keycode(&keyboard),
        };
        let Some(keycode) = keycode else { return Err(invalid(format!("No spare keycode to type keysym 0x{keysym:x}"))) };
        self.conn.request_void(encode_change_keyboard_mapping(keycode, 2, &[keysym, keysym])?).await?;
        self.bindings.borrow_mut().insert(keysym, keycode);
        // Our own MappingNotify follows; until then the cache would not know the new binding.
        *self.keyboard_cache.borrow_mut() = None;
        Ok(KeyPosition { keycode, shift: false })
    }

    /// The highest keycode without keysyms that no binding has. Keycodes voxl may claim come last: voxl takes its scratch keycodes
    /// from a fixed list of the ones empty at its start and never looks again, so a binding of ours there could be overwritten.
    fn spare_keycode(&self, keyboard: &Keyboard) -> Option<u8> {
        let bindings = self.bindings.borrow();
        let taken: IndexSet<u8> = bindings.values().copied().collect();
        let spare = |keycode: &u8| !taken.contains(keycode) && keyboard.keysyms_of(*keycode).iter().all(|keysym| *keysym == 0);
        let candidates = || (keyboard.min_keycode..=keyboard.max_keycode).rev().filter(spare);
        candidates().find(|keycode| !VOXL_SCRATCH_KEYCODES.contains(keycode)).or_else(|| candidates().next())
    }

    fn point(&self, x: i64, y: i64) -> Result<DesktopPoint> {
        let DesktopSize { width, height } = self.display.get();
        if x < 0 || y < 0 || x >= width || y >= height {
            return Err(invalid(format!("({x}, {y}) is outside the {width}×{height} display")));
        }
        Ok(DesktopPoint { x, y })
    }

    // Clipboard

    async fn set_clipboard(self: &Rc<Self>, text: &str, signal: Option<AbortSignal>) -> Result<()> {
        if text.len() > DESKTOP_CLIPBOARD_MAX_BYTES {
            return Err(invalid(format!("The clipboard text is larger than {DESKTOP_CLIPBOARD_MAX_BYTES} bytes")));
        }
        self.assert_open()?;
        throw_if_aborted(signal.as_ref())?;
        let (this, text) = (self.clone(), text.to_owned());
        self.exclusive(async move {
            this.assert_open()?;
            throw_if_aborted(signal.as_ref())?;
            this.own_clipboard(text).await.map_err(not_running)
        })
        .await
    }

    async fn own_clipboard(self: &Rc<Self>, text: String) -> Result<()> {
        let time = self.server_time()?.await?;
        // Set before the request: a SelectionRequest may follow it at once.
        *self.clipboard.borrow_mut() = Some(OwnedClipboard { text, time });
        self.conn.request_void(encode_set_selection_owner(self.helper.get(), self.atoms.clipboard, time)).await?;
        if self.conn.get_selection_owner(self.atoms.clipboard).await? != self.helper.get() {
            *self.clipboard.borrow_mut() = None;
            return Err(no_clipboard("Another client kept the clipboard."));
        }
        Ok(())
    }

    async fn get_clipboard(self: &Rc<Self>) -> Result<String> {
        self.assert_open()?;
        let this = self.clone();
        self.exclusive(async move {
            this.assert_open()?;
            this.read_clipboard().await.map_err(not_running)
        })
        .await
    }

    async fn read_clipboard(self: &Rc<Self>) -> Result<String> {
        let Self { conn, atoms, .. } = &**self;
        let helper = self.helper.get();
        let owner = conn.get_selection_owner(atoms.clipboard).await?;
        if owner == NONE {
            return Ok(String::new());
        }
        let ours = self.clipboard.borrow().as_ref().filter(|_| owner == helper).map(|clipboard| clipboard.text.clone());
        if let Some(text) = ours {
            return Ok(text);
        }
        for target in [atoms.utf8_string, predefined_atom::STRING] {
            conn.request_void(encode_delete_property(helper, atoms.selection)).await?;
            let notify = self.convert_selection(target).await?;
            if notify.property == NONE {
                continue;
            }
            let property = conn.get_property(helper, atoms.selection, Some(ANY_PROPERTY_TYPE), Some(DESKTOP_CLIPBOARD_MAX_BYTES as i64 + 1)).await?;
            let Some(property) = property else { return Err(no_clipboard("The clipboard owner answered without the text.")) };
            // An INCR transfer is left unstarted (the property is not deleted); the next read deletes it.
            if property.r#type == atoms.incr {
                return Err(no_clipboard("The clipboard holds a large incremental (INCR) transfer, which is not supported."));
            }
            conn.request_void(encode_delete_property(helper, atoms.selection)).await?;
            if property.value.len() > DESKTOP_CLIPBOARD_MAX_BYTES {
                return Err(no_clipboard(format!("The clipboard holds more than {DESKTOP_CLIPBOARD_MAX_BYTES} bytes.")));
            }
            if property.format != 8 {
                return Err(no_clipboard("The clipboard does not hold text."));
            }
            let decode = if property.r#type == predefined_atom::STRING { rt::buffer::to_latin1 } else { rt::buffer::to_utf8 };
            return Ok(decode(&property.value));
        }
        Err(no_clipboard("The clipboard does not hold text."))
    }

    /// ConvertSelection(CLIPBOARD) into the helper window's property, waiting ≤ 2 s for the owner's SelectionNotify.
    async fn convert_selection(self: &Rc<Self>, target: u32) -> Result<SelectionNotifyEvent> {
        let time = self.server_time()?.await?;
        let done = Deferred::new();
        let answer = done.promise();
        let this = self.clone();
        let message = format!("The clipboard owner did not answer within {} s.", CLIPBOARD_TIMEOUT_MS / 1000);
        let timer = set_timeout(CLIPBOARD_TIMEOUT_MS, move || this.fail_selection(no_clipboard(message)));
        *self.selection_waiter.borrow_mut() = Some(SelectionWaiter { target, time, timer, done });
        let sent = self.conn.request_void(encode_convert_selection(self.helper.get(), self.atoms.clipboard, target, self.atoms.selection, time));
        let (this, own) = (self.clone(), answer.clone());
        rt::spawn(async move {
            if let Err(error) = sent.await
                && !own.is_settled()
            {
                this.fail_selection(error);
            }
        })
        .detach();
        answer.await
    }
    fn fail_selection(&self, error: rt::Error) {
        if let Some(waiter) = self.selection_waiter.take() {
            waiter.timer.clear();
            waiter.done.reject(error);
        }
    }

    /// The server's current time: a zero-length append to the helper's property, read from its PropertyNotify (ICCCM §2.1).
    fn server_time(self: &Rc<Self>) -> Result<Promise<Result<u32>>> {
        let append = encode_change_property(property_mode::APPEND, self.helper.get(), self.atoms.timestamp, predefined_atom::STRING, 8, &[])?;
        let waiter = Deferred::new();
        let time = waiter.promise();
        self.timestamp_waiters.borrow_mut().push_back(waiter.clone());
        let sent = self.conn.request_void(append);
        let this = self.clone();
        rt::spawn(async move {
            if let Err(error) = sent.await {
                this.timestamp_waiters.borrow_mut().retain(|other| !other.promise().ptr_eq(&waiter.promise()));
                waiter.reject(error);
            }
        })
        .detach();
        Ok(time)
    }

    /// Answer a SelectionRequest for the clipboard we own (TARGETS, UTF8_STRING, STRING, TEXT); refuse anything else.
    async fn answer_selection_request(&self, event: SelectionRequestEvent) {
        let atoms = &self.atoms;
        let text = self.clipboard.borrow().as_ref().map(|clipboard| clipboard.text.clone());
        // Obsolete clients name no property: the target doubles as one.
        let property = if event.property == NONE { event.target } else { event.property };
        let value = match text {
            Some(text) if event.owner == self.helper.get() && event.selection == atoms.clipboard => match event.target {
                target if target == atoms.targets => {
                    let targets = [atoms.targets, atoms.utf8_string, predefined_atom::STRING, atoms.text];
                    Some((predefined_atom::ATOM, 32, targets.into_iter().flat_map(u32::to_le_bytes).collect()))
                }
                target if target == atoms.utf8_string || target == atoms.text => Some((atoms.utf8_string, 8, text.into_bytes())),
                predefined_atom::STRING => Some((predefined_atom::STRING, 8, latin1(&text))),
                _ => None,
            },
            _ => None,
        };
        let answered = match value {
            // Failed: the requestor's window went away (or the connection), and the answer below says no.
            Some((r#type, format, data)) => self.write_property(event.requestor, property, r#type, format, &data).await.is_ok(),
            None => false,
        };
        let notify = encode_selection_notify(event.time, event.requestor, event.selection, event.target, if answered { property } else { NONE });
        if let Ok(send) = encode_send_event(false, event.requestor, 0, &notify) {
            let _ = self.conn.request_void(send).await;
        }
    }

    /// ChangeProperty in pieces that fit the server's request length: the first replaces, the rest append.
    async fn write_property(&self, window: u32, property: u32, r#type: u32, format: u8, data: &[u8]) -> Result<()> {
        // 24 bytes of ChangeProperty header; the piece stays a whole number of 4-byte units.
        let piece_bytes = ((self.conn.setup.maximum_request_length * 4 - 24) & !3).max(4) as usize;
        let mut posts = Vec::new();
        let mut offset = 0;
        loop {
            let piece = &data[offset..data.len().min(offset + piece_bytes)];
            let mode = if offset == 0 { property_mode::REPLACE } else { property_mode::APPEND };
            posts.push(self.conn.post(encode_change_property(mode, window, property, r#type, format, piece)?));
            offset += piece.len();
            if offset >= data.len() {
                break;
            }
        }
        self.conn.sync().await?;
        for post in posts {
            post.await?;
        }
        Ok(())
    }

    // Events, lifecycle

    fn on_event(self: &Rc<Self>, event: &XEvent) {
        match event {
            XEvent::Other(event) if event.code == self.damage_first_event.wrapping_add(DAMAGE_NOTIFY) && self.damage.get() != 0 => {
                let notify = decode_damage_notify(&event.data);
                if notify.damage == self.damage.get() {
                    self.on_damage(&notify.area);
                }
            }
            XEvent::ConfigureNotify(event) if event.window == self.conn.root() => self.on_root_resize(DesktopSize { width: event.width, height: event.height }),
            XEvent::MappingNotify(event) if matches!(event.request, mapping_request::KEYBOARD | mapping_request::MODIFIER) => {
                self.mapping_generation.set(self.mapping_generation.get() + 1);
                *self.keyboard_cache.borrow_mut() = None;
            }
            XEvent::PropertyNotify(event) if event.window == self.helper.get() && event.atom == self.atoms.timestamp => {
                let waiter = self.timestamp_waiters.borrow_mut().pop_front();
                if let Some(waiter) = waiter {
                    waiter.resolve(Ok(event.time));
                }
            }
            XEvent::SelectionRequest(event) => {
                let (this, event) = (self.clone(), *event);
                rt::spawn(async move { this.answer_selection_request(event).await }).detach();
            }
            XEvent::SelectionClear(event) if event.owner == self.helper.get() && event.selection == self.atoms.clipboard => {
                // A clear older than our latest acquisition is about an earlier ownership.
                self.clipboard.borrow_mut().take_if(|clipboard| event.time >= clipboard.time);
            }
            XEvent::SelectionNotify(event) if event.requestor == self.helper.get() && event.selection == self.atoms.clipboard => {
                let waiter = self.selection_waiter.borrow_mut().take_if(|waiter| event.target == waiter.target && event.time == waiter.time);
                if let Some(waiter) = waiter {
                    waiter.timer.clear();
                    waiter.done.resolve(Ok(*event));
                }
            }
            _ => {}
        }
    }

    fn on_dropped(&self) {
        self.dropped.set(true);
        let error = refusal(DesktopAutomationErrorCode::DesktopNotRunning, "The desktop's X connection closed.");
        self.fail_waits(&error);
        self.fail_selection(error);
        self.listeners.take().iter().for_each(Subscription::off);
    }

    fn close(self: &Rc<Self>) -> Promise<()> {
        let closing = self.closing.borrow().clone();
        if let Some(closing) = closing {
            return closing;
        }
        let this = self.clone();
        let closing = rt::spawn(async move { this.shutdown().await });
        *self.closing.borrow_mut() = Some(closing.clone());
        closing
    }

    /// After the running call: release held buttons, restore bound keycodes, give up the clipboard, then close.
    async fn shutdown(self: &Rc<Self>) {
        self.fail_waits(&refusal(DesktopAutomationErrorCode::DesktopNotRunning, "The desktop automation closed."));
        if !self.dropped.get() {
            let this = self.clone();
            let clean_up = self.exclusive(async move { this.release_all().await });
            let _ = rt::time::timeout(CLOSE_TIMEOUT_MS, clean_up).await;
        }
        *self.clipboard.borrow_mut() = None;
        self.conn.close();
    }

    async fn release_all(&self) -> Result<()> {
        let conn = &self.conn;
        let io = InputBatch::new(conn.clone(), self.xtest, None);
        let held = self.held_buttons.borrow().clone();
        for button in held {
            io.button(button, false).await?;
        }
        self.held_buttons.borrow_mut().clear();
        let _ = io.flush().await;
        let bound = !self.bindings.borrow().is_empty();
        if bound {
            // Fresh: restore only bindings that are still ours.
            *self.keyboard_cache.borrow_mut() = None;
            let _ = self.keyboard().await;
            let keycodes: Vec<u8> = self.bindings.take().into_values().collect();
            let restore = |keycode| Ok(conn.request_void(encode_change_keyboard_mapping(keycode, 2, &[0, 0])?));
            for restored in keycodes.into_iter().map(restore).collect::<Result<Vec<_>>>()? {
                let _ = restored.await;
            }
        }
        // With our acquisition time the request does nothing if another client has taken it since.
        let clipboard = self.clipboard.take();
        if let Some(clipboard) = clipboard {
            let _ = conn.request_void(encode_set_selection_owner(NONE, self.atoms.clipboard, clipboard.time)).await;
        }
        let _ = conn.request_void(encode_damage_destroy(self.damage_opcode, self.damage.get())).await;
        Ok(())
    }

    /// Run a job after the ones before it. It never starts within this call.
    fn exclusive<T: Clone + 'static>(&self, job: impl Future<Output = Result<T>> + 'static) -> Promise<Result<T>> {
        let before = self.chain.borrow().clone();
        let run = rt::spawn(async move {
            if before.is_settled() {
                after_microtasks(1).await;
            } else {
                before.await;
            }
            job.await
        });
        let ended = run.clone();
        let chain = rt::spawn(async move {
            let _ = ended.await;
        });
        *self.chain.borrow_mut() = chain;
        run
    }

    fn assert_open(&self) -> Result<()> {
        if self.closed() {
            let message = if self.dropped.get() { "The desktop's X connection closed." } else { "The desktop automation closed." };
            return Err(refusal(DesktopAutomationErrorCode::DesktopNotRunning, message));
        }
        Ok(())
    }

    /// A rectangle clipped to the display; `INVALID_ARGUMENT` when nothing of it is on screen.
    fn clip(&self, rect: DesktopRect) -> Result<DesktopRect> {
        let DesktopSize { width, height } = self.display.get();
        let (x0, y0) = (rect.x.max(0), rect.y.max(0));
        let (x1, y1) = (width.min(rect.x.saturating_add(rect.width)), height.min(rect.y.saturating_add(rect.height)));
        if x1 <= x0 || y1 <= y0 {
            return Err(invalid(format!("The region is outside the {width}×{height} display")));
        }
        Ok(DesktopRect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 })
    }
}

/// Release keys in reverse press order.
async fn release_keys(io: &InputBatch, pressed: &[u8]) -> Result<()> {
    for keycode in pressed.iter().rev() {
        io.key(*keycode, false).await?;
    }
    Ok(())
}

fn assert_button(button: XButton) -> Result<()> {
    if (1..=7).contains(&button) { Ok(()) } else { Err(invalid("button must be 1–7")) }
}

#[async_trait(?Send)]
impl DesktopAutomation for X11DesktopAutomation {
    fn size(&self) -> DesktopSize {
        self.0.display.get()
    }
    fn seq(&self) -> i64 {
        self.0.sequence.get()
    }
    async fn pointer(&self) -> Result<DesktopPoint> {
        self.0.pointer().await
    }
    async fn capture(&self, region: Option<DesktopRect>) -> Result<DesktopCapture> {
        self.0.capture(region).await
    }
    async fn wait(&self, options: DesktopWaitOptions) -> Result<DesktopWaitResult> {
        self.0.wait(options)?.await
    }
    async fn r#move(&self, x: i64, y: i64, signal: Option<AbortSignal>) -> Result<()> {
        self.0.r#move(x, y, signal).await
    }
    async fn button(&self, button: XButton, down: bool, signal: Option<AbortSignal>) -> Result<()> {
        self.0.button(button, down, signal).await
    }
    async fn click(&self, x: i64, y: i64, button: XButton, count: i64, modifiers: &[DesktopModifier], signal: Option<AbortSignal>) -> Result<()> {
        self.0.click(DesktopPoint { x, y }, button, count, modifiers, signal).await
    }
    async fn drag(&self, from: DesktopPoint, to: DesktopPoint, button: XButton, modifiers: &[DesktopModifier], signal: Option<AbortSignal>) -> Result<()> {
        self.0.drag(from, to, button, modifiers, signal).await
    }
    async fn scroll(
        &self,
        at: Option<DesktopPoint>,
        direction: DesktopScrollDirection,
        amount: i64,
        modifiers: &[DesktopModifier],
        signal: Option<AbortSignal>,
    ) -> Result<()> {
        self.0.scroll(at, direction, amount, modifiers, signal).await
    }
    async fn key(&self, combo: &str, repeat: i64, signal: Option<AbortSignal>) -> Result<()> {
        self.0.key(combo, repeat, signal).await
    }
    async fn r#type(&self, text: &str, signal: Option<AbortSignal>) -> Result<()> {
        self.0.r#type(text, signal).await
    }
    async fn get_clipboard(&self) -> Result<String> {
        self.0.get_clipboard().await
    }
    async fn set_clipboard(&self, text: &str, signal: Option<AbortSignal>) -> Result<()> {
        self.0.set_clipboard(text, signal).await
    }
    fn on_resize(&self, listener: Rc<dyn Fn(DesktopSize)>) -> Subscription {
        self.0.resized.on(move |size| listener(*size))
    }
    async fn close(&self) -> Result<()> {
        self.0.close().await;
        Ok(())
    }
    fn closed(&self) -> bool {
        self.0.closed()
    }
    fn owns_clipboard(&self) -> bool {
        self.0.clipboard.borrow().is_some() && !self.0.closed()
    }
}

#[cfg(test)]
#[path = "engine_test.rs"]
mod engine_test;
#[cfg(test)]
#[path = "engine_integration_test.rs"]
mod engine_integration_test;
