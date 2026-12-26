//! Port of apps/daemon/src/desktops/automation/engine.test.ts
//!
//! The automation engine against an in-memory X server that speaks the subset it uses: keymap and XTEST bookkeeping, properties and
//! selections, a framebuffer for GetImage, and DAMAGE / resize events the test pushes. Timers (click spacing, waits, the clipboard
//! timeout) run on the paused clock.
use super::*;
use bytes::Bytes;
use orq_desktops_x11_1::desktops::automation::pixels::{ImageByteOrder, pixels_to_rgb};
use orq_desktops_x11_1::desktops::x11::connection::X11Error;
use rt::abort::AbortController;
use rt::stream::{Duplex, DuplexOptions};
use rt::time::{advance, mock_now};

const ROOT: u32 = 0x1e5;
const XTEST: u8 = 133;
const XFIXES: u8 = 139;
const DAMAGE: u8 = 144;
const DAMAGE_EVENT: u8 = 94;
const OTHER_CLIENT: u32 = 0x0060_0001;
const STRING: u32 = 31;

/// Keysyms used by the fake keymap.
mod xk {
    pub const A_LOWER: u32 = 0x61;
    pub const A: u32 = 0x41;
    pub const ONE: u32 = 0x31;
    pub const EXCLAM: u32 = 0x21;
    pub const SHIFT_L: u32 = 0xffe1;
    pub const CONTROL_L: u32 = 0xffe3;
    pub const RETURN: u32 = 0xff0d;
    pub const ALT_L: u32 = 0xffe9;
    pub const META_L: u32 = 0xffe7;
    pub const EACUTE: u32 = 0xe9;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Input {
    KeyPress(u8),
    KeyRelease(u8),
    ButtonPress(u8),
    ButtonRelease(u8),
    Motion(i64, i64),
}
use Input::{ButtonPress, ButtonRelease, KeyPress as Press, KeyRelease as Release, Motion};

struct Request {
    opcode: u8,
    minor: u8,
    sequence: u16,
    buf: Bytes,
}

struct FakeOptions {
    width: i64,
    height: i64,
    image_byte_order: ImageByteOrder,
    depth: u8,
    bits_per_pixel: u8,
    /// In 4-byte units.
    maximum_request_length: u16,
    /// Keycodes from 8 (24: up to 31).
    keycodes: usize,
}
impl Default for FakeOptions {
    fn default() -> Self {
        Self { width: 64, height: 48, image_byte_order: ImageByteOrder::Lsb, depth: 24, bits_per_pixel: 32, maximum_request_length: 0xffff, keycodes: 24 }
    }
}

const MIN_KEYCODE: usize = 8;
const SHIFT: u8 = 10;
const CONTROL: u8 = 11;
const RETURN: u8 = 12;
const ALT: u8 = 13;

/// keycodes 8–31 (2 keysyms each): a/A, 1/!, Shift_L, Control_L, Return, Alt_L/Meta_L; the rest unbound.
fn keymap(keycodes: usize) -> Vec<[u32; 2]> {
    let mut map = vec![[xk::A_LOWER, xk::A], [xk::ONE, xk::EXCLAM], [xk::SHIFT_L, 0], [xk::CONTROL_L, 0], [xk::RETURN, 0], [xk::ALT_L, xk::META_L]];
    map.resize(keycodes, [0, 0]);
    map
}

fn u16_at(buf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([buf[at], buf[at + 1]])
}
fn u32_at(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
}
/// A zeroed buffer with bytes written at offsets.
fn filled(length: usize, writes: &[(usize, &[u8])]) -> Vec<u8> {
    let mut buf = vec![0; length];
    for (at, bytes) in writes {
        buf[*at..*at + bytes.len()].copy_from_slice(bytes);
    }
    buf
}
fn le16(value: i64) -> [u8; 2] {
    (value as u16).to_le_bytes()
}
fn le32(value: u32) -> [u8; 4] {
    value.to_le_bytes()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Property {
    r#type: u32,
    format: u8,
    data: Vec<u8>,
}
#[derive(Clone, Copy)]
struct Convert {
    requestor: u32,
    selection: u32,
    target: u32,
    property: u32,
    time: u32,
}
type OnConvert = Rc<dyn Fn(&FakeXServer, Convert)>;
type FailWhen = Box<dyn Fn(&Request) -> Option<u8>>;

struct FakeXServer {
    options: FakeOptions,
    stream: Duplex,
    requests: RefCell<Vec<Request>>,
    inputs: RefCell<Vec<Input>>,
    keymap: RefCell<Vec<[u32; 2]>>,
    /// Every ChangeKeyboardMapping: first keycode and its keysyms.
    mapping_changes: RefCell<Vec<(u8, Vec<u32>)>>,
    properties: RefCell<IndexMap<(u32, u32), Property>>,
    /// Selection → owner and time.
    owners: RefCell<IndexMap<u32, (u32, u32)>>,
    /// SendEvent: destination and event.
    sent: RefCell<Vec<(u32, Bytes)>>,
    atoms: RefCell<IndexSet<String>>,
    pointer: Cell<DesktopPoint>,
    /// Answers a ConvertSelection (the test plays the other client).
    on_convert: RefCell<Option<OnConvert>>,
    /// An X error code to fail the request.
    fail_when: RefCell<Option<FailWhen>>,
    size: Cell<(i64, i64)>,
    time: Cell<u32>,
    sequence: Cell<u16>,
    pending_bytes: RefCell<BytesMut>,
    setup_seen: Cell<bool>,
    watched: RefCell<IndexSet<u32>>,
    waiters: RefCell<Vec<Deferred<()>>>,
    damage_id: Cell<u32>,
}

impl FakeXServer {
    fn new(options: FakeOptions) -> Rc<Self> {
        Rc::new_cyclic(|this: &std::rc::Weak<Self>| {
            let this = this.clone();
            let stream = Duplex::new(DuplexOptions::new().read(|_, _| {}).write(move |_, chunk, done| {
                if let Some(this) = this.upgrade() {
                    this.on_write(&chunk);
                }
                done.ok();
            }));
            Self {
                stream,
                requests: RefCell::default(),
                inputs: RefCell::default(),
                keymap: RefCell::new(keymap(options.keycodes)),
                mapping_changes: RefCell::default(),
                properties: RefCell::default(),
                owners: RefCell::default(),
                sent: RefCell::default(),
                atoms: RefCell::default(),
                pointer: Cell::default(),
                on_convert: RefCell::default(),
                fail_when: RefCell::default(),
                size: Cell::new((options.width, options.height)),
                time: Cell::new(1000),
                sequence: Cell::new(0),
                pending_bytes: RefCell::default(),
                setup_seen: Cell::new(false),
                watched: RefCell::default(),
                waiters: RefCell::default(),
                damage_id: Cell::new(0),
                options,
            }
        })
    }

    fn on_write(&self, chunk: &Bytes) {
        if self.setup_seen.replace(true) {
            self.pending_bytes.borrow_mut().extend_from_slice(chunk);
            while let Some(buf) = self.next_request() {
                self.sequence.set(self.sequence.get().wrapping_add(1));
                self.handle(Request { opcode: buf[0], minor: buf[1], sequence: self.sequence.get(), buf });
            }
        } else {
            self.out(self.setup());
        }
        for waiter in self.waiters.take() {
            waiter.resolve(());
        }
    }
    fn next_request(&self) -> Option<Bytes> {
        let mut pending = self.pending_bytes.borrow_mut();
        let length = if pending.len() < 4 { return None } else { usize::from(u16_at(&pending, 2)) * 4 };
        (pending.len() >= length).then(|| pending.split_to(length).freeze())
    }

    fn atom(&self, name: &str) -> u32 {
        0x100 + self.atoms.borrow_mut().insert_full(name.into()).0 as u32
    }

    /// Resolves once `predicate` holds, re-checked after every request.
    async fn until(&self, predicate: impl Fn(&Self) -> bool) {
        while !predicate(self) {
            let waiter = Deferred::new();
            self.waiters.borrow_mut().push(waiter.clone());
            waiter.promise().await;
        }
    }
    fn count(&self, matches: impl Fn(&Request) -> bool) -> usize {
        self.requests.borrow().iter().filter(|request| matches(request)).count()
    }
    fn last_opcode(&self) -> Option<u8> {
        self.requests.borrow().last().map(|request| request.opcode)
    }

    /// The framebuffer: pixel (x, y) is RGB (x * 4, y * 4, x + y), each modulo 256.
    fn color(x: i64, y: i64) -> [u8; 3] {
        [(x * 4) as u8, (y * 4) as u8, (x + y) as u8]
    }

    fn damage(&self, x: i64, y: i64, width: i64, height: i64) {
        let (screen_width, screen_height) = self.size.get();
        #[rustfmt::skip]
        self.out(filled(32, &[
            (0, &[DAMAGE_EVENT]), (4, &le32(ROOT)), (8, &le32(self.damage_id.get())), (16, &le16(x)), (18, &le16(y)), (20, &le16(width)),
            (22, &le16(height)), (28, &le16(screen_width)), (30, &le16(screen_height)),
        ]));
    }

    fn resize_root(&self, width: i64, height: i64) {
        self.size.set((width, height));
        self.out(filled(32, &[(0, &[22]), (4, &le32(ROOT)), (8, &le32(ROOT)), (20, &le16(width)), (22, &le16(height))]));
    }

    /// Another client asks the clipboard owner for `target` into `property` on its window.
    fn selection_request(&self, target: u32, property: u32, time: u32) {
        let clipboard = self.atom("CLIPBOARD");
        let owner = self.owners.borrow().get(&clipboard).map_or(0, |(owner, _)| *owner);
        #[rustfmt::skip]
        self.out(filled(32, &[
            (0, &[30]), (4, &le32(time)), (8, &le32(owner)), (12, &le32(OTHER_CLIENT)), (16, &le32(clipboard)), (20, &le32(target)), (24, &le32(property)),
        ]));
    }

    /// As another client: write a property on `window` and send it a SelectionNotify.
    fn answer_convert(&self, request: Convert, value: Option<(u32, &[u8])>) {
        if let Some((r#type, data)) = value {
            self.set_property(request.requestor, request.property, Property { r#type, format: 8, data: data.into() }, 0);
        }
        let property = if value.is_some() { request.property } else { 0 };
        self.out(encode_selection_notify(request.time, request.requestor, request.selection, request.target, property));
    }

    /// Keys and buttons the input log leaves pressed.
    fn held(&self) -> Vec<Held> {
        let mut down = IndexSet::new();
        for input in self.inputs.borrow().iter() {
            match *input {
                Press(code) => down.insert((true, code)),
                Release(code) => down.shift_remove(&(true, code)),
                ButtonPress(code) => down.insert((false, code)),
                ButtonRelease(code) => down.shift_remove(&(false, code)),
                Motion(..) => false,
            };
        }
        down.into_iter().map(|(key, code)| if key { Held::Key(code) } else { Held::Button(code) }).collect()
    }

    fn out(&self, buf: impl Into<Bytes>) {
        // Never inside the client's write: it registers the reply's request only after write returns.
        let (stream, buf) = (self.stream.clone(), buf.into());
        rt::next_tick(move || {
            stream.push(buf);
        });
    }

    /// `fields` start at byte 8.
    fn reply(&self, sequence: u16, byte1: u8, fields: &[(usize, &[u8])], extra: &[u8]) {
        let mut buf = filled(32, &[(0, &[1, byte1]), (2, &sequence.to_le_bytes()), (4, &le32(extra.len() as u32 / 4))]);
        for (at, bytes) in fields {
            buf[8 + at..8 + at + bytes.len()].copy_from_slice(bytes);
        }
        buf.extend_from_slice(extra);
        self.out(buf);
    }

    fn setup(&self) -> Vec<u8> {
        let FakeOptions { width, height, depth, bits_per_pixel, maximum_request_length, .. } = self.options;
        let byte_order = u8::from(self.options.image_byte_order == ImageByteOrder::Msb);
        let max_keycode = (MIN_KEYCODE + self.options.keycodes - 1) as u8;
        #[rustfmt::skip]
        let fixed = filled(32, &[
            (4, &le32(0x0040_0000)), (8, &le32(0x001f_ffff)), (16, &le16(4)), (18, &maximum_request_length.to_le_bytes()), (20, &[1, 1, byte_order]),
            (26, &[MIN_KEYCODE as u8, max_keycode]),
        ]);
        let format = vec![depth, bits_per_pixel, 32, 0, 0, 0, 0, 0];
        let screen = filled(40, &[(0, &le32(ROOT)), (20, &le16(width)), (22, &le16(height)), (32, &le32(0x21)), (38, &[depth, 1])]);
        let depth_head = vec![depth, 0, 1, 0, 0, 0, 0, 0];
        let visual = filled(24, &[(0, &le32(0x21)), (4, &[4, 8]), (8, &le32(0xff0000)), (12, &le32(0x00ff00)), (16, &le32(0x0000ff))]);
        let body = [fixed, b"Fake".to_vec(), format, screen, depth_head, visual].concat();
        [filled(8, &[(0, &[1]), (2, &le16(11)), (6, &le16(body.len() as i64 / 4))]), body].concat()
    }

    fn set_property(&self, window: u32, property: u32, mut value: Property, mode: u8) {
        {
            let mut properties = self.properties.borrow_mut();
            if let Some(old) = properties.get(&(window, property)).filter(|_| mode == 2) {
                value.data = [&old.data[..], &value.data].concat();
            }
            properties.insert((window, property), value);
        }
        self.property_notify(window, property, 0);
    }

    fn property_notify(&self, window: u32, atom: u32, state: u8) {
        if self.watched.borrow().contains(&window) {
            let time = self.time.replace(self.time.get() + 1);
            self.out(filled(32, &[(0, &[28]), (4, &le32(window)), (8, &le32(atom)), (12, &le32(time)), (16, &[state])]));
        }
    }

    fn handle(&self, request: Request) {
        let Request { opcode, minor, sequence, .. } = request;
        let buf = request.buf.clone();
        let failure = self.fail_when.borrow().as_ref().and_then(|fail_when| fail_when(&request));
        self.requests.borrow_mut().push(request);
        if let Some(code) = failure {
            return self.out(filled(32, &[(1, &[code]), (2, &sequence.to_le_bytes()), (8, &[minor, 0, opcode])]));
        }
        let u32 = |at: usize| u32_at(&buf, at);
        let name = || String::from_utf8(buf[8..8 + usize::from(u16_at(&buf, 4))].to_vec()).unwrap();
        let depth = self.options.depth;
        match opcode {
            1 => {
                // CreateWindow: remember windows that asked for PropertyChange.
                if u32(28) & 0x800 != 0 && u32(32) & 0x0040_0000 != 0 {
                    self.watched.borrow_mut().insert(u32(4));
                }
            }
            2 => {}
            14 => {
                let (width, height) = self.size.get();
                self.reply(sequence, depth, &[(0, &le32(ROOT)), (8, &le16(width)), (10, &le16(height))], &[]);
            }
            16 => self.reply(sequence, 0, &[(0, &le32(self.atom(&name())))], &[]),
            18 => {
                let format = buf[16];
                let length = u32(20) as usize * usize::from(format / 8);
                self.set_property(u32(4), u32(8), Property { r#type: u32(12), format, data: buf[24..24 + length].to_vec() }, minor);
            }
            19 => {
                let removed = self.properties.borrow_mut().shift_remove(&(u32(4), u32(8)));
                if removed.is_some() {
                    self.property_notify(u32(4), u32(8), 1);
                }
            }
            20 => {
                let Some(value) = self.properties.borrow().get(&(u32(4), u32(8))).cloned() else { return self.reply(sequence, 0, &[], &[]) };
                let start = u32(16) as usize * 4;
                let end = value.data.len().min(start + u32(20) as usize * 4);
                let mut slice = value.data[start..end].to_vec();
                let after = le32((value.data.len() - end) as u32);
                let items = le32(slice.len() as u32 / u32::from(value.format / 8));
                slice.resize(slice.len().next_multiple_of(4), 0);
                self.reply(sequence, value.format, &[(0, &le32(value.r#type)), (4, &after), (8, &items)], &slice);
            }
            22 => {
                self.owners.borrow_mut().insert(u32(8), (u32(4), u32(12)));
            }
            23 => {
                let owner = self.owners.borrow().get(&u32(4)).map_or(0, |(owner, _)| *owner);
                self.reply(sequence, 0, &[(0, &le32(owner))], &[]);
            }
            24 => {
                let on_convert = self.on_convert.borrow().clone();
                if let Some(on_convert) = on_convert {
                    on_convert(self, Convert { requestor: u32(4), selection: u32(8), target: u32(12), property: u32(16), time: u32(20) });
                }
            }
            25 => self.sent.borrow_mut().push((u32(4), buf.slice(12..44))),
            38 => {
                let DesktopPoint { x, y } = self.pointer.get();
                self.reply(sequence, 1, &[(0, &le32(ROOT)), (8, &le16(x)), (10, &le16(y))], &[]);
            }
            43 => self.reply(sequence, 0, &[], &[]),
            73 => {
                let [x0, y0, width, height] = [8, 10, 12, 14].map(|at| i64::from(u16_at(&buf, at)));
                let mut data = Vec::with_capacity((width * height * 4) as usize);
                for (y, x) in (y0..y0 + height).flat_map(|y| (x0..x0 + width).map(move |x| (y, x))) {
                    let [r, g, b] = Self::color(x, y);
                    let pixel = [0, r, g, b];
                    if self.options.image_byte_order == ImageByteOrder::Msb { data.extend(pixel) } else { data.extend(pixel.iter().rev()) }
                }
                self.reply(sequence, depth, &[(0, &le32(0x21))], &data);
            }
            98 => {
                let known: Option<[u8; 3]> = match name().as_str() {
                    "XTEST" => Some([1, XTEST, 0]),
                    "XFIXES" => Some([1, XFIXES, 90]),
                    "DAMAGE" => Some([1, DAMAGE, DAMAGE_EVENT]),
                    _ => None,
                };
                self.reply(sequence, 0, &[(0, &known.unwrap_or_default())], &[]);
            }
            100 => {
                let (first, per) = (buf[4], usize::from(buf[5]));
                for i in 0..usize::from(minor) {
                    let keysyms: Vec<u32> = (0..per).map(|k| u32(8 + (i * per + k) * 4)).collect();
                    let level = |at: usize| keysyms.get(at).copied().unwrap_or(0);
                    self.keymap.borrow_mut()[usize::from(first) + i - MIN_KEYCODE] = [level(0), level(1)];
                    self.mapping_changes.borrow_mut().push((first + i as u8, keysyms));
                }
                self.out(filled(32, &[(0, &[34]), (4, &[1, first, minor])]));
            }
            101 => {
                let first = usize::from(buf[4]) - MIN_KEYCODE;
                let extra: Vec<u8> = self.keymap.borrow()[first..first + usize::from(buf[5])].iter().flatten().flat_map(|keysym| le32(*keysym)).collect();
                self.reply(sequence, 2, &[], &extra);
            }
            // One keycode per modifier: Shift, Lock, Control, Mod1 (Alt), Mod2–Mod5.
            119 => self.reply(sequence, 1, &[], &[SHIFT, 0, CONTROL, ALT, 0, 0, 0, 0]),
            XTEST if minor == 0 => self.reply(sequence, 2, &[(0, &le16(2))], &[]),
            XTEST => {
                assert_eq!(minor, 2);
                let detail = buf[5];
                let input = match buf[4] {
                    2 => Press(detail),
                    3 => Release(detail),
                    4 => ButtonPress(detail),
                    5 => ButtonRelease(detail),
                    _ => Motion(u16_at(&buf, 24).into(), u16_at(&buf, 26).into()),
                };
                if let Motion(x, y) = input {
                    self.pointer.set(DesktopPoint { x, y });
                }
                self.inputs.borrow_mut().push(input);
            }
            XFIXES | DAMAGE => {
                if minor == 0 {
                    self.reply(sequence, 0, &[(0, &buf[4..12])], &[]);
                } else if opcode == DAMAGE && minor == 1 {
                    self.damage_id.set(u32(4));
                }
            }
            _ => panic!("fake X server: unexpected request {opcode}.{minor}"),
        }
    }
}

async fn open_with(options: FakeOptions) -> (Rc<FakeXServer>, Rc<dyn DesktopAutomation>) {
    let server = FakeXServer::new(options);
    let stream = server.stream.clone();
    let connect = move || {
        let stream = stream.clone();
        Box::pin(async move { Ok(stream) }) as rt::LocalBoxFuture<'static, _>
    };
    let target = DesktopAutomationTarget { display: 1, connect: Rc::new(connect), read_authority: Rc::new(|| Box::pin(async { Ok(vec![]) })) };
    let engine = open_desktop_automation(target).await.unwrap();
    (server, engine)
}
async fn open() -> (Rc<FakeXServer>, Rc<dyn DesktopAutomation>) {
    open_with(FakeOptions::default()).await
}

/// Starts a call now, as a TS call that is not awaited does.
fn start<T: Clone + 'static, F: Future<Output = Result<T>> + 'static>(engine: &Rc<dyn DesktopAutomation>, call: impl FnOnce(Rc<dyn DesktopAutomation>) -> F) -> Promise<Result<T>> {
    rt::spawn(call(engine.clone()))
}
fn start_wait(engine: &Rc<dyn DesktopAutomation>, options: DesktopWaitOptions) -> Promise<Result<DesktopWaitResult>> {
    start(engine, |engine| async move { engine.wait(options).await })
}

/// Every task that is ready has run its course (the fake server answers in ticks).
async fn drain() {
    after_microtasks(20).await;
}
/// A round trip: every event the server sent before it has been handled.
async fn round_trip(engine: &Rc<dyn DesktopAutomation>) {
    engine.pointer().await.unwrap();
}

fn code_of<T: std::fmt::Debug>(result: Result<T>) -> DesktopAutomationErrorCode {
    let error = result.unwrap_err();
    error.downcast_ref::<DesktopAutomationError>().unwrap_or_else(|| panic!("{error:?}")).code
}
fn waited(changed: bool, timed_out: bool, seq: i64, waited_ms: i64) -> DesktopWaitResult {
    DesktopWaitResult { changed, timed_out, seq, waited_ms }
}
fn rect(x: i64, y: i64, width: i64, height: i64) -> DesktopRect {
    DesktopRect { x, y, width, height }
}
fn at(x: i64, y: i64) -> DesktopPoint {
    DesktopPoint { x, y }
}
use DesktopAutomationErrorCode::{ClipboardUnavailable, DesktopNotRunning, DesktopUnsupportedVisual, InvalidArgument};

// DesktopAutomation input

/// type: unshifted, shifted and unmapped keysyms; the temporary binding is restored on close
#[rt::test]
async fn type_unshifted_shifted_and_unmapped_keysyms() {
    let (server, engine) = open().await;
    engine.r#type("aA!\né", None).await.unwrap();
    // é has no keycode: the highest spare (31) is bound to it.
    assert_eq!(*server.mapping_changes.borrow(), [(31, vec![xk::EACUTE, xk::EACUTE])]);
    #[rustfmt::skip]
    assert_eq!(*server.inputs.borrow(), [
        Press(8), Release(8), Press(SHIFT), Press(8), Release(8), Release(SHIFT), Press(SHIFT), Press(9), Release(9), Release(SHIFT),
        Press(RETURN), Release(RETURN), Press(31), Release(31),
    ]);
    // Typing it again reuses the binding.
    engine.r#type("é", None).await.unwrap();
    assert_eq!(server.mapping_changes.borrow().len(), 1);
    engine.close().await.unwrap();
    assert_eq!(server.mapping_changes.borrow().last(), Some(&(31, vec![0, 0])));
    assert_eq!(server.keymap.borrow()[31 - MIN_KEYCODE], [0, 0]);
    assert!(engine.closed());
    engine.close().await.unwrap();
}

/// a keysym is bound outside the spare keycodes voxl takes while there is such a spare
#[rt::test]
async fn a_keysym_is_bound_outside_the_spare_keycodes_voxl_takes() {
    // A full keymap (8–255): voxl's scratch list holds 253–255 and 251, so 252 is the highest left.
    let (server, engine) = open_with(FakeOptions { keycodes: 248, ..Default::default() }).await;
    engine.r#type("é", None).await.unwrap();
    assert_eq!(*server.mapping_changes.borrow(), [(252, vec![xk::EACUTE, xk::EACUTE])]);
    engine.close().await.unwrap();
}

/// bindings are kept for the 8 most recent keysyms; a ninth reuses the least recent's keycode
#[rt::test]
async fn bindings_are_kept_for_the_8_most_recent_keysyms() {
    let (server, engine) = open().await;
    engine.r#type("αβγδεζηθι", None).await.unwrap();
    let bound: Vec<u8> = server.mapping_changes.borrow().iter().map(|(keycode, _)| *keycode).collect();
    assert_eq!(bound.iter().collect::<IndexSet<_>>().len(), 8);
    assert_eq!(bound[8], bound[0], "ι takes α's keycode");
    assert_eq!(server.mapping_changes.borrow()[8].1, [0x0100_03b9, 0x0100_03b9]);
    engine.close().await.unwrap();
    // Every keycode still bound is restored, and only once.
    let changes = server.mapping_changes.borrow();
    let restores = &changes[9..];
    assert_eq!(restores.iter().map(|(_, keysyms)| keysyms.clone()).collect::<Vec<_>>(), vec![vec![0, 0]; 8]);
    assert_eq!(restores.iter().map(|(keycode, _)| *keycode).collect::<IndexSet<_>>().len(), 8);
}

/// key: modifiers in order, released in reverse; names are case-insensitive; unknown names and control characters are refused
#[rt::test]
async fn key_modifiers_in_order_released_in_reverse() {
    let (server, engine) = open().await;
    engine.key("Ctrl+ALT+return", 2, None).await.unwrap();
    let combo = [Press(CONTROL), Press(ALT), Press(RETURN), Release(RETURN), Release(ALT), Release(CONTROL)];
    assert_eq!(server.inputs.take(), [combo, combo].concat());
    // A shifted character gets Shift around it…
    engine.key("ctrl+!", 1, None).await.unwrap();
    assert_eq!(server.inputs.take(), [Press(CONTROL), Press(SHIFT), Press(9), Release(9), Release(SHIFT), Release(CONTROL)]);
    // …unless the combo holds Shift already.
    engine.key("shift+A", 1, None).await.unwrap();
    assert_eq!(server.inputs.take(), [Press(SHIFT), Press(8), Release(8), Release(SHIFT)]);
    // "+" itself is the key after a "+"; the keymap lacks it, so it is bound.
    engine.key("ctrl++", 1, None).await.unwrap();
    assert_eq!(*server.mapping_changes.borrow(), [(31, vec![0x2b, 0x2b])]);
    assert_eq!(server.inputs.take(), [Press(CONTROL), Press(31), Release(31), Release(CONTROL)]);
    assert_eq!(code_of(engine.key("ctrl+", 1, None).await), InvalidArgument);
    assert_eq!(code_of(engine.key("ctrl+nosuchkey", 1, None).await), InvalidArgument);
    assert_eq!(code_of(engine.r#type("a\u{7}b", None).await), InvalidArgument);
    assert_eq!(*server.inputs.borrow(), [], "a refused call presses nothing");
    engine.close().await.unwrap();
}

/// a call that fails halfway releases what it pressed
#[rt::test]
async fn a_call_that_fails_halfway_releases_what_it_pressed() {
    let (server, engine) = open().await;
    // The server refuses the first button press (BadValue): the double click stops at its first barrier.
    let refused = |request: &Request| (request.opcode == XTEST && request.minor == 2 && request.buf[4] == 4).then_some(2);
    *server.fail_when.borrow_mut() = Some(Box::new(refused));
    let error = engine.click(1, 1, 1, 2, &[DesktopModifier::Ctrl], None).await.unwrap_err();
    assert_eq!(error.downcast_ref::<X11Error>().map(|error| error.code), Some(2));
    assert_eq!(*server.inputs.borrow(), [Motion(1, 1), Press(CONTROL), ButtonRelease(1), Release(CONTROL)]);
    assert!(server.held().is_empty());
    engine.close().await.unwrap();
}

/// an aborted signal stops input between its steps and releases what it pressed; a call queued with it never starts
#[rt::test(paused)]
async fn an_aborted_signal_stops_input_between_its_steps() {
    let (server, engine) = open().await;
    let taken_over = AbortController::new();
    let (first, second) = (Some(taken_over.signal()), Some(taken_over.signal()));
    let dragged = start(&engine, |engine| async move { engine.drag(at(0, 0), at(50, 40), 1, &[DesktopModifier::Ctrl], first).await });
    let queued = start(&engine, |engine| async move { engine.click(5, 5, 1, 1, &[], second).await });
    // The press, then the barrier before the first step.
    server.until(|server| server.inputs.borrow().contains(&ButtonPress(1)) && server.last_opcode() == Some(43)).await;
    drain().await;
    let reason = rt::Error::new("the user took over");
    taken_over.abort_with(reason.clone());
    advance(20).await;
    assert!(dragged.await.unwrap_err().same(&reason));
    assert!(queued.await.unwrap_err().same(&reason));
    let motions: Vec<_> = server.inputs.borrow().iter().filter(|input| matches!(input, Motion(..))).copied().collect();
    assert_eq!(motions, [Motion(0, 0)], "no step after the abort, and no click");
    assert!(server.held().is_empty());
    engine.close().await.unwrap();
}

/// click holds modifiers around count clicks 60 ms apart; mouse_down stays held until mouse_up or close
#[rt::test(paused)]
async fn click_holds_modifiers_around_count_clicks_60_ms_apart() {
    let (server, engine) = open().await;
    let clicked = start(&engine, |engine| async move { engine.click(10, 20, 1, 2, &[DesktopModifier::Shift], None).await });
    // The first click, then the sync barrier before the pause.
    server.until(|server| server.inputs.borrow().len() == 4 && server.last_opcode() == Some(43)).await;
    drain().await;
    assert_eq!(*server.inputs.borrow(), [Motion(10, 20), Press(SHIFT), ButtonPress(1), ButtonRelease(1)]);
    advance(60).await;
    clicked.await.unwrap();
    assert_eq!(server.inputs.borrow()[4..], [ButtonPress(1), ButtonRelease(1), Release(SHIFT)]);
    assert_eq!(code_of(engine.click(64, 0, 1, 1, &[], None).await), InvalidArgument);

    engine.button(3, true, None).await.unwrap();
    assert!(server.held() == [Held::Button(3)]);
    engine.button(3, false, None).await.unwrap();
    assert!(server.held().is_empty());
    engine.button(2, true, None).await.unwrap();
    engine.close().await.unwrap();
    assert!(server.held().is_empty(), "close releases the held button");
}

// DesktopAutomation damage and waits

fn idle(idle_ms: i64, timeout_ms: i64) -> DesktopWaitOptions {
    DesktopWaitOptions::new(DesktopWaitFor::Idle, idle_ms, timeout_ms)
}
fn change(timeout_ms: i64) -> DesktopWaitOptions {
    DesktopWaitOptions::new(DesktopWaitFor::Change, 0, timeout_ms)
}

/// idle resolves once the region has been still for idleMs, pushed back by damage inside it
#[rt::test(paused)]
async fn idle_resolves_once_the_region_has_been_still_for_idle_ms() {
    mock_now(0);
    let (server, engine) = open().await;
    let settled = start_wait(&engine, DesktopWaitOptions { region: Some(rect(0, 0, 32, 32)), ..idle(500, 10_000) });
    advance(200).await;
    server.damage(20, 20, 4, 4);
    round_trip(&engine).await;
    // Damage outside the region does not count.
    advance(100).await;
    server.damage(40, 40, 4, 4);
    round_trip(&engine).await;
    advance(200).await;
    round_trip(&engine).await;
    assert!(!settled.is_settled(), "still 300 ms after the change inside the region");
    advance(200).await;
    assert_eq!(settled.await.unwrap(), waited(true, false, 2, 700));
    // Already still: still for idleMs from the wait's start, not from the last change long before.
    let from_now = start_wait(&engine, idle(100, 1_000));
    advance(99).await;
    round_trip(&engine).await;
    assert!(!from_now.is_settled(), "an already still screen still waits idleMs");
    advance(1).await;
    assert_eq!(from_now.await.unwrap(), waited(false, false, 2, 100));
    // A notBefore earlier than the last change counts from that change.
    assert_eq!(engine.wait(DesktopWaitOptions { not_before: Some(0), ..idle(100, 1_000) }).await.unwrap(), waited(false, false, 2, 0));
    engine.close().await.unwrap();
}

/// idle times out when the screen keeps changing
#[rt::test(paused)]
async fn idle_times_out_when_the_screen_keeps_changing() {
    mock_now(0);
    let (server, engine) = open().await;
    let result = start_wait(&engine, idle(300, 1_000));
    for _ in 0..5 {
        advance(200).await;
        server.damage(0, 0, 1, 1);
        round_trip(&engine).await;
    }
    // The deadline passes before the fifth change.
    assert_eq!(result.await.unwrap(), waited(true, true, 4, 1_000));
    engine.close().await.unwrap();
}

/// change resolves on damage in the region after `since`, at once for a change already seen, and times out
#[rt::test(paused)]
async fn change_resolves_on_damage_in_the_region_after_since() {
    mock_now(0);
    let (server, engine) = open().await;
    assert_eq!(engine.seq(), 0);
    let changed = start_wait(&engine, DesktopWaitOptions { region: Some(rect(32, 0, 32, 16)), ..change(5_000) });
    server.damage(0, 0, 16, 16);
    round_trip(&engine).await;
    advance(50).await;
    server.damage(40, 8, 2, 2);
    assert_eq!(changed.await.unwrap(), waited(true, false, 2, 50));
    // The block changed at seq 2: a wait since 1 needs no new damage.
    let seen = DesktopWaitOptions { since: Some(1), region: Some(rect(40, 0, 8, 8)), ..change(5_000) };
    assert_eq!(engine.wait(seen).await.unwrap(), waited(true, false, 2, 0));
    let quiet = start_wait(&engine, change(5_000));
    advance(5_000).await;
    assert_eq!(quiet.await.unwrap(), waited(false, true, 2, 5_000));
    // Each batch of notifications is subtracted.
    server.until(|server| server.count(|request| request.opcode == DAMAGE && request.minor == 3) > 0).await;
    engine.close().await.unwrap();
}

/// a region is watched by the 16×16 blocks it touches: a live wait and one since an earlier seq agree at its edge
#[rt::test(paused)]
async fn a_region_is_watched_by_the_blocks_it_touches() {
    mock_now(0);
    let (server, engine) = open().await;
    // The region (44–47) and the damage (40–41) share block 32–47 but no pixel.
    let edge = DesktopWaitOptions { region: Some(rect(44, 0, 4, 4)), ..change(1_000) };
    let live = start_wait(&engine, edge.clone());
    server.damage(40, 0, 2, 2);
    round_trip(&engine).await;
    advance(1_000).await;
    assert_eq!(live.await.unwrap(), waited(true, false, 1, 0));
    assert_eq!(engine.wait(DesktopWaitOptions { since: Some(0), ..edge }).await.unwrap(), waited(true, false, 1, 0));
    engine.close().await.unwrap();
}

/// a resize bumps the sequence, notifies listeners and ends change waits; an abort rejects
#[rt::test(paused)]
async fn a_resize_bumps_the_sequence_and_ends_change_waits() {
    mock_now(0);
    let (server, engine) = open().await;
    let sizes = Rc::new(RefCell::new(Vec::new()));
    let seen = sizes.clone();
    engine.on_resize(Rc::new(move |size| seen.borrow_mut().push(size)));
    let changed = start_wait(&engine, DesktopWaitOptions { region: Some(rect(0, 0, 8, 8)), ..change(5_000) });
    server.resize_root(80, 40);
    assert_eq!(changed.await.unwrap(), waited(true, false, 1, 0));
    let resized = DesktopSize { width: 80, height: 40 };
    assert_eq!(*sizes.borrow(), [resized]);
    assert_eq!(engine.size(), resized);

    let controller = AbortController::new();
    let aborted = start_wait(&engine, DesktopWaitOptions { signal: Some(controller.signal()), ..idle(1_000, 5_000) });
    controller.abort();
    assert_eq!(aborted.await.unwrap_err().name(), "AbortError");
    let closing = start_wait(&engine, change(5_000));
    engine.close().await.unwrap();
    assert_eq!(code_of(closing.await), DesktopNotRunning);
}

// DesktopAutomation capture

async fn converts_pixels(image_byte_order: ImageByteOrder) {
    let (server, engine) = open_with(FakeOptions { image_byte_order, ..Default::default() }).await;
    server.pointer.set(at(5, 6));
    let capture = engine.capture(Some(rect(10, 4, 3, 2))).await.unwrap();
    let format = DesktopPixelFormat { byte_order: image_byte_order, red_mask: 0xff0000, green_mask: 0xff00, blue_mask: 0xff };
    let expected = DesktopCapture {
        width: 3,
        height: 2,
        origin: at(10, 4),
        pixels: capture.pixels.clone(),
        format,
        seq: 0,
        display: DesktopSize { width: 64, height: 48 },
        cursor: at(5, 6),
    };
    assert_eq!(capture, expected);
    let colors: Vec<u8> = (4..6).flat_map(|y| (10..13).flat_map(move |x| FakeXServer::color(x, y))).collect();
    assert_eq!(pixels_to_rgb(&capture.pixels, &capture.format, 6).unwrap(), colors);
    assert_eq!(capture.pixels.len(), 6 * 4, "nothing else in its buffer");
    engine.close().await.unwrap();
}

/// converts LSBFirst pixels to RGB for a region, with the sequence and the cursor
#[rt::test]
async fn converts_lsb_first_pixels_to_rgb_for_a_region() {
    converts_pixels(ImageByteOrder::Lsb).await;
}

/// converts MSBFirst pixels to RGB for a region, with the sequence and the cursor
#[rt::test]
async fn converts_msb_first_pixels_to_rgb_for_a_region() {
    converts_pixels(ImageByteOrder::Msb).await;
}

/// a large screen is read in bands whose replies fit the message cap
#[rt::test]
async fn a_large_screen_is_read_in_bands() {
    let (server, engine) = open_with(FakeOptions { width: 1024, height: 1100, ..Default::default() }).await;
    let capture = engine.capture(None).await.unwrap();
    let bands: Vec<_> = server.requests.borrow().iter().filter(|request| request.opcode == 73).map(|request| i64::from(u16_at(&request.buf, 14))).collect();
    assert_eq!(bands, [1023, 77]);
    assert!(bands.iter().all(|rows| 32 + rows * 1024 * 4 <= MAX_SERVER_MESSAGE_BYTES));
    let rgb = pixels_to_rgb(&capture.pixels, &capture.format, 1024 * 1100).unwrap();
    let color_at = |x: usize, y: usize| rgb[(y * 1024 + x) * 3..][..3].to_vec();
    assert_eq!(color_at(1023, 1099), FakeXServer::color(1023, 1099));
    assert_eq!(color_at(7, 1023), FakeXServer::color(7, 1023));
    engine.close().await.unwrap();
}

/// a 16-bit display is refused as an unsupported visual
#[rt::test]
async fn a_16_bit_display_is_refused() {
    let (_server, engine) = open_with(FakeOptions { depth: 16, bits_per_pixel: 16, ..Default::default() }).await;
    assert_eq!(code_of(engine.capture(None).await), DesktopUnsupportedVisual);
    engine.close().await.unwrap();
}

// DesktopAutomation clipboard

/// setClipboard owns CLIPBOARD and answers TARGETS, UTF8_STRING, STRING and TEXT; refuses other targets
#[rt::test]
async fn set_clipboard_owns_the_selection_and_answers_its_targets() {
    // A small request limit makes the text go out in several ChangeProperty pieces.
    let (server, engine) = open_with(FakeOptions { maximum_request_length: 64, ..Default::default() }).await;
    let text = format!("héllo € {}", "x".repeat(600));
    engine.set_clipboard(&text, None).await.unwrap();
    let clipboard = server.atom("CLIPBOARD");
    let (owner, time) = server.owners.borrow()[&clipboard];
    assert!(owner != 0 && time >= 1000, "owned with a server timestamp, not CurrentTime");

    let answer = async |target: u32, property: u32| {
        let before = server.sent.borrow().len();
        server.selection_request(target, property, 77);
        server.until(|server| server.sent.borrow().len() > before).await;
        let (destination, event) = server.sent.borrow().last().unwrap().clone();
        assert_eq!(destination, OTHER_CLIENT);
        assert_eq!(event[0], 31);
        assert_eq!(u32_at(&event, 4), 77, "the request's time is echoed");
        assert_eq!(u32_at(&event, 16), target);
        (u32_at(&event, 20), server.properties.borrow().get(&(OTHER_CLIENT, property)).cloned())
    };
    let utf8 = server.atom("UTF8_STRING");
    let (notified, value) = answer(utf8, 0x500).await;
    assert_eq!(notified, 0x500);
    assert_eq!(value, Some(Property { r#type: utf8, format: 8, data: text.clone().into_bytes() }));
    assert!(server.count(|request| request.opcode == 18 && u32_at(&request.buf, 4) == OTHER_CLIENT) > 1, "sent in pieces");

    let (_, targets) = answer(server.atom("TARGETS"), 0x501).await;
    let atoms: Vec<u32> = targets.unwrap().data.chunks(4).map(|atom| u32_at(atom, 0)).collect();
    assert_eq!(atoms, [server.atom("TARGETS"), utf8, STRING, server.atom("TEXT")]);

    let (_, latin1) = answer(STRING, 0x502).await;
    let latin1 = latin1.unwrap();
    assert_eq!(latin1.r#type, STRING);
    assert_eq!(rt::buffer::to_latin1(&latin1.data), format!("héllo ? {}", "x".repeat(600)));

    // An obsolete client naming no property gets the target as the property.
    assert_eq!(answer(server.atom("TEXT"), 0).await.0, server.atom("TEXT"));
    assert_eq!(answer(server.atom("image/png"), 0x503).await, (0, None));

    // Reading back what we own needs no conversion.
    assert_eq!(engine.get_clipboard().await.unwrap(), text);
    assert!(engine.owns_clipboard());
    engine.close().await.unwrap();
    assert_eq!(server.owners.borrow()[&clipboard].0, 0, "close gives the selection up");
    assert!(!engine.owns_clipboard());
}

/// getClipboard converts from the owner, falls back to STRING, refuses INCR, times out after 2 s
#[rt::test(paused)]
async fn get_clipboard_converts_from_the_owner() {
    let (server, engine) = open().await;
    let clipboard = server.atom("CLIPBOARD");
    let utf8 = server.atom("UTF8_STRING");
    assert_eq!(engine.get_clipboard().await.unwrap(), "", "no owner");

    let on_convert = |answer: OnConvert| *server.on_convert.borrow_mut() = Some(answer);
    server.owners.borrow_mut().insert(clipboard, (0x700001, 1));
    on_convert(Rc::new(move |server, request| {
        assert_eq!(request.selection, clipboard);
        assert_ne!(request.time, 0, "a server timestamp, not CurrentTime");
        server.answer_convert(request, (request.target == utf8).then_some((utf8, "naïve ✓".as_bytes())));
    }));
    assert_eq!(engine.get_clipboard().await.unwrap(), "naïve ✓");
    let helper = server.requests.borrow().iter().find(|request| request.opcode == 24).map(|request| u32_at(&request.buf, 4)).unwrap();
    let transfer = (helper, server.atom("_ORQUESTER_SELECTION"));
    assert!(!server.properties.borrow().contains_key(&transfer), "the transfer property is deleted after reading");

    // UTF8_STRING refused: STRING is Latin-1.
    on_convert(Rc::new(|server, request| server.answer_convert(request, (request.target == STRING).then_some((STRING, &[0x63, 0x61, 0x66, 0xe9])))));
    assert_eq!(engine.get_clipboard().await.unwrap(), "café");

    on_convert(Rc::new(|server, request| server.answer_convert(request, Some((server.atom("INCR"), &[0; 4])))));
    let incremental = engine.get_clipboard().await;
    assert!(incremental.as_ref().unwrap_err().message().contains("INCR"));
    assert_eq!(code_of(incremental), ClipboardUnavailable);

    on_convert(Rc::new(|_, _| {}));
    let silent = start(&engine, |engine| async move { engine.get_clipboard().await });
    server.until(|server| server.count(|request| request.opcode == 24) == 5).await;
    advance(2_000).await;
    let silent = silent.await;
    assert!(silent.as_ref().unwrap_err().message().contains("2 s"));
    assert_eq!(code_of(silent), ClipboardUnavailable);
    engine.close().await.unwrap();
}
