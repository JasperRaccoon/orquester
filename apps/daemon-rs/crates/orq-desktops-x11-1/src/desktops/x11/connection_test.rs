//! Port of apps/daemon/src/desktops/x11/connection.test.ts
use super::super::protocol::{encode_select_input, longs, opcode, u32_at};
use super::*;
use rt::stream::DuplexOptions;

type OnRequest = Rc<dyn Fn(&Rc<FakeServer>, &Bytes, usize)>;

/// An in-memory X server end: records the client's requests and lets the test answer.
struct FakeServer {
    stream: Duplex,
    requests: RefCell<Vec<Bytes>>,
    waiters: RefCell<Vec<Deferred<()>>>,
    setup_seen: Cell<bool>,
    on_request: RefCell<Option<OnRequest>>,
}
impl FakeServer {
    fn new() -> Rc<Self> {
        Rc::new_cyclic(|this: &std::rc::Weak<Self>| {
            let this = this.clone();
            let stream = Duplex::new(DuplexOptions::new().read(|_, _| {}).write(move |_, chunk, done| {
                if let Some(this) = this.upgrade() {
                    this.on_write(chunk);
                }
                done.ok();
            }));
            Self { stream, requests: RefCell::default(), waiters: RefCell::default(), setup_seen: Cell::new(false), on_request: RefCell::default() }
        })
    }
    fn on_write(self: &Rc<Self>, chunk: Bytes) {
        if self.setup_seen.replace(true) {
            self.requests.borrow_mut().push(chunk.clone());
            let on_request = self.on_request.borrow().clone();
            if let Some(on_request) = on_request {
                on_request(self, &chunk, self.requests.borrow().len());
            }
        }
        for waiter in self.waiters.take() {
            waiter.resolve(());
        }
    }
    /// Answers each request in a microtask of its own.
    fn answer(&self, answer: impl Fn(&Bytes, u16) -> Option<Bytes> + 'static) {
        let answer = Rc::new(answer);
        *self.on_request.borrow_mut() = Some(Rc::new(move |this, request, sequence| {
            let (this, answer, request) = (this.clone(), answer.clone(), request.clone());
            rt::next_tick(move || {
                if let Some(reply) = answer(&request, sequence as u16) {
                    this.push(reply);
                }
            });
        }));
    }
    fn push(&self, buf: impl Into<Bytes>) {
        self.stream.push(buf.into());
    }
    /// Resolves once the client has sent `count` requests (after the setup).
    async fn until_requests(&self, count: usize) {
        while self.requests.borrow().len() < count {
            let waiter = Deferred::new();
            self.waiters.borrow_mut().push(waiter.clone());
            waiter.promise().await;
        }
    }
    fn request(&self, at: usize) -> Bytes {
        self.requests.borrow()[at].clone()
    }
}

fn setup_success() -> Bytes {
    let mut body = vec![0; 32 + 40];
    body[4..12].copy_from_slice(&longs(&[0x0040_0000, 0x001f_ffff])); // resource-id-base, resource-id-mask
    body[20] = 1; // one screen, no formats, empty vendor
    body[32..36].copy_from_slice(&longs(&[0x1e5]));
    body[52..54].copy_from_slice(&1024u16.to_le_bytes());
    body[54..56].copy_from_slice(&768u16.to_le_bytes());
    let mut head = vec![1, 0, 11, 0, 0, 0, 0, 0];
    head[6] = (body.len() / 4) as u8;
    [head, body].concat().into()
}

fn reply_with(sequence: u16, fields: &[u32], byte1: u8, extra: &[u8]) -> Bytes {
    let mut buf = vec![1, byte1];
    buf.extend(sequence.to_le_bytes());
    buf.extend(longs(&[extra.len() as u32 / 4]));
    buf.extend(longs(fields));
    buf.resize(32, 0);
    buf.extend_from_slice(extra);
    buf.into()
}
fn reply(sequence: u16) -> Bytes {
    reply_with(sequence, &[], 0, &[])
}
fn atom_reply(sequence: u16, atom: u32) -> Bytes {
    reply_with(sequence, &[atom], 0, &[])
}
fn xerror(sequence: u16, code: u8, bad_value: u32, major: u8) -> Bytes {
    let mut buf = vec![0, code];
    buf.extend(sequence.to_le_bytes());
    buf.extend(longs(&[bad_value]));
    buf.resize(32, 0);
    buf[10] = major;
    buf.into()
}

async fn connected() -> (Rc<FakeServer>, Rc<X11Connection>) {
    let server = FakeServer::new();
    let pending = X11Connection::handshake(server.stream.clone(), None, None);
    // The setup reply may arrive in pieces.
    let setup = setup_success();
    server.push(setup.slice(..5));
    server.push(setup.slice(5..));
    let conn = pending.await.unwrap();
    (server, conn)
}

/// `once(emitter, name)`.
fn once<E: Clone + 'static>(emitter: &Emitter<E>) -> Promise<E> {
    let done = Deferred::new();
    let promise = done.promise();
    emitter.once(move |event| {
        done.resolve(event.clone());
    });
    promise
}
fn x11_error<T: std::fmt::Debug>(result: Result<T>) -> X11Error {
    *result.unwrap_err().downcast_ref::<X11Error>().expect("an X11Error")
}
fn is_closed_error<T: std::fmt::Debug>(result: Result<T>) -> bool {
    result.unwrap_err().is::<X11ConnectionClosedError>()
}

/// handshake exposes the root and rejects a refusal with the reason
#[rt::test]
async fn handshake_exposes_the_root_and_rejects_a_refusal() {
    let (_server, conn) = connected().await;
    assert_eq!(conn.root(), 0x1e5);
    assert_eq!(conn.setup.screens[0].width, 1024);

    let server = FakeServer::new();
    let pending = X11Connection::handshake(server.stream.clone(), None, None);
    let reason = b"No protocol specified\n\0\0";
    server.push([&[0, 22, 0, 0, 0, 0, (reason.len() / 4) as u8, 0], &reason[..]].concat());
    let error = pending.await.err().unwrap();
    assert_eq!(error.downcast_ref::<X11SetupError>().unwrap().reason, "No protocol specified\n");
}

/// handshake fails when the stream closes first
#[rt::test]
async fn handshake_fails_when_the_stream_closes_first() {
    let server = FakeServer::new();
    let pending = X11Connection::handshake(server.stream.clone(), None, None);
    server.stream.destroy();
    assert!(pending.await.err().unwrap().is::<X11ConnectionClosedError>());
}

/// replies resolve the request with the matching sequence number
#[rt::test]
async fn replies_resolve_the_matching_request() {
    let (server, conn) = connected().await;
    let a = conn.intern_atom("A", false);
    let b = conn.intern_atom("B", false);
    server.until_requests(2).await;
    assert_eq!(server.request(0)[0], opcode::INTERN_ATOM);
    // Both replies in one chunk.
    server.push([atom_reply(1, 0x101), atom_reply(2, 0x102)].concat());
    assert_eq!(a.await.unwrap(), 0x101);
    assert_eq!(b.await.unwrap(), 0x102);
}

/// an error rejects only its own request
#[rt::test]
async fn an_error_rejects_only_its_own_request() {
    let (server, conn) = connected().await;
    let bad = conn.get_geometry(0x999);
    let good = conn.intern_atom("OK", false);
    server.until_requests(2).await;
    server.push(xerror(1, 9, 0x999, opcode::GET_GEOMETRY));
    server.push(atom_reply(2, 0x200));
    let error = x11_error(bad.await);
    assert_eq!((error.code, error.bad_value), (9, 0x999));
    assert_eq!(good.await.unwrap(), 0x200);
}

/// void requests resolve after processing and reject their own server error
#[rt::test]
async fn void_requests_resolve_or_reject_with_their_own_error() {
    let (server, conn) = connected().await;
    // Answer whichever query the client uses to synchronize with the server.
    server.answer(|request, sequence| {
        if request[0] != opcode::CHANGE_WINDOW_ATTRIBUTES {
            return Some(reply(sequence));
        }
        (u32_at(request, 4) == 0x400002).then(|| xerror(sequence, 3, 0x400002, opcode::CHANGE_WINDOW_ATTRIBUTES))
    });
    conn.select_input(0x400001, 0x400000).await.unwrap();
    let error = x11_error(conn.select_input(0x400002, 0x400000).await);
    assert_eq!((error.code, error.bad_value), (3, 0x400002));
}

/// sequence numbers widen across the 16-bit wrap
#[rt::test]
async fn sequence_numbers_widen_across_the_wrap() {
    let (server, conn) = connected().await;
    for sequence in 1..=0xfffe {
        let pending = conn.intern_atom("padding", false);
        server.push(atom_reply(sequence, 7));
        pending.await.unwrap();
    }
    let a = conn.intern_atom("A", false); // wire 0xffff
    let b = conn.intern_atom("B", false); // wire 0x0000
    server.until_requests(0x10000).await;
    server.push(atom_reply(0xffff, 1));
    server.push(atom_reply(0x0000, 2));
    assert_eq!(a.await.unwrap(), 1);
    assert_eq!(b.await.unwrap(), 2);
}

/// GetProperty reads a long value in chunks
#[rt::test]
async fn get_property_reads_a_long_value_in_chunks() {
    const CHUNK: usize = 16_384 * 4;
    let (server, conn) = connected().await;
    let value: Vec<u8> = (0..CHUNK + 12).map(|i| i as u8).collect();
    let property = conn.get_property(0x1e5, 0x150, Some(0), None);
    server.until_requests(1).await;
    let chunk = |sequence, part: &[u8], after| reply_with(sequence, &[0x150, after, part.len() as u32], 8, part);
    server.push(chunk(1, &value[..CHUNK], 12));
    server.until_requests(2).await;
    assert_eq!(u32_at(&server.request(1), 16), 16_384, "the second read starts at the next long");
    server.push(chunk(2, &value[CHUNK..], 0));
    let result = property.await.unwrap().unwrap();
    assert!(result.value == value);
    assert_eq!(result.format, 8);
}

/// GetProperty returns null for a missing property
#[rt::test]
async fn get_property_returns_none_for_a_missing_property() {
    let (server, conn) = connected().await;
    let property = conn.get_property(0x1e5, 0x150, None, None);
    server.until_requests(1).await;
    server.push(reply(1));
    assert_eq!(property.await.unwrap(), None);
}

/// a multi-MiB reply arriving in small reads, with its header straddling reads, is dispatched whole
#[rt::test]
async fn a_multi_mib_reply_in_small_reads_is_dispatched_whole() {
    let (server, conn) = connected().await;
    let mut pixels = vec![0; 3 * 1024 * 1024];
    for (i, page) in pixels.chunks_mut(4096).enumerate() {
        page[0] = i as u8;
    }
    let image = reply_with(1, &[0x21], 24, &pixels);
    let pending = conn.get_image(0x1e5, &DesktopRect { x: 0, y: 0, width: 1024, height: 768 });
    server.until_requests(1).await;
    assert_eq!(server.request(0)[0], opcode::GET_IMAGE);
    // A 7-byte read leaves the header short of 32 bytes; then 64 KiB reads.
    server.push(image.slice(..7));
    for offset in (7..image.len()).step_by(65_536) {
        server.push(image.slice(offset..image.len().min(offset + 65_536)));
    }
    let result = pending.await.unwrap();
    assert_eq!((result.depth, result.visual), (24, 0x21));
    assert!(result.data == pixels);
}

/// post() settles at the next sync and rejects only with its own error
#[rt::test]
async fn post_settles_at_the_next_sync() {
    let (server, conn) = connected().await;
    server.answer(|request, sequence| {
        if request[0] == opcode::GET_INPUT_FOCUS {
            return Some(reply(sequence));
        }
        (u32_at(request, 4) == 0x400002).then(|| xerror(sequence, 2, 0x400002, request[0]))
    });
    let ok = conn.post(encode_select_input(0x400001, 0));
    let bad = conn.post(encode_select_input(0x400002, 0));
    // Nothing tells the client they were processed until a reply comes back.
    server.until_requests(2).await;
    assert!(!ok.is_settled() && !bad.is_settled());
    conn.sync().await.unwrap();
    ok.await.unwrap();
    assert_eq!(x11_error(bad.await).code, 2);
    assert_eq!(server.requests.borrow().len(), 3, "one sync for both");
}

/// allocateId hands out distinct ids within the setup's range
#[rt::test]
async fn allocate_id_hands_out_distinct_ids() {
    let (_server, conn) = connected().await;
    let (a, b) = (conn.allocate_id().unwrap(), conn.allocate_id().unwrap());
    assert_ne!(a, b);
    for id in [a, b] {
        assert_eq!(id & !conn.setup.resource_id_mask, conn.setup.resource_id_base);
    }
}

/// events split across chunks are dispatched whole
#[rt::test]
async fn events_split_across_chunks_are_dispatched_whole() {
    let (server, conn) = connected().await;
    let mut event = [vec![28, 0, 0, 0], longs(&[0x1e5, 0x160])].concat();
    event.resize(32, 0);
    let received = once(&conn.events.event);
    server.push(event[..10].to_vec());
    server.push(event[10..].to_vec());
    assert!(matches!(received.await, XEvent::PropertyNotify(_)));
}

/// an unexpected close rejects pending requests and reports the error
#[rt::test]
async fn an_unexpected_close_rejects_pending_requests() {
    let (server, conn) = connected().await;
    let pending = conn.intern_atom("A", false);
    let closed = once(&conn.events.close);
    server.stream.destroy_with(Error::new("reset"));
    assert!(is_closed_error(pending.await));
    let error = closed.await.unwrap();
    assert!(error.is::<X11ConnectionClosedError>());
    assert!(error.message().contains("reset"));
    assert!(is_closed_error(conn.intern_atom("B", false).await));
}

/// a reply declaring more than the cap closes the connection instead of buffering it
#[rt::test]
async fn an_oversized_reply_closes_the_connection() {
    let (server, conn) = connected().await;
    let pending = conn.intern_atom("A", false);
    let closed = once(&conn.events.close);
    // A reply header whose length field says ~16 GiB follows.
    let mut huge = reply(1).to_vec();
    huge[4..8].fill(0xff);
    server.push(huge);
    rt::promise::after_microtasks(12).await; // drain the stream's error and close
    assert!(conn.is_closed(), "an oversized frame must close the connection");
    let error = closed.await.unwrap();
    assert!(error.is::<X11ConnectionClosedError>());
    let cause = error.cause().and_then(|cause| cause.downcast_ref::<X11MessageTooLargeError>()).unwrap();
    assert!(cause.length > MAX_SERVER_MESSAGE_BYTES);
    assert!(is_closed_error(pending.await));
}

/// close() reports a null error
#[rt::test]
async fn close_reports_no_error() {
    let (_server, conn) = connected().await;
    let closed = once(&conn.events.close);
    conn.close();
    assert!(closed.await.is_none());
    assert!(conn.is_closed());
}
