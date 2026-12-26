//! `Sender`: frames going out.
use crate::deflate::Extension;
use bytes::Bytes;
use rt::http::Socket;
use rt::{Error, Result};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

pub(crate) type SendCallback = Box<dyn FnOnce(Result<()>)>;
/// `generateMask(mask)`.
pub type GenerateMask = Rc<dyn Fn(&mut [u8; 4])>;

/// `isValidStatusCode(code)`.
pub(crate) fn is_valid_status_code(code: u16) -> bool {
    matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999)
}

/// How one frame is written.
struct Frame {
    opcode: u8,
    fin: bool,
    rsv1: bool,
    mask: bool,
}
struct Queued {
    data: Bytes,
    compress: bool,
    frame: Frame,
    done: Option<SendCallback>,
}
/// What `send` was asked for.
pub(crate) struct Send {
    pub binary: bool,
    pub compress: bool,
    pub fin: bool,
    pub mask: bool,
}

pub(crate) struct Sender {
    socket: Socket,
    extension: Option<Rc<Extension>>,
    generate_mask: Option<GenerateMask>,
    first_fragment: Cell<bool>,
    compress: Cell<bool>,
    /// Bytes that wait for a compression.
    pub buffered: Cell<usize>,
    queue: RefCell<VecDeque<Queued>>,
    deflating: Cell<bool>,
}
impl Sender {
    pub fn new(socket: Socket, extension: Option<Rc<Extension>>, generate_mask: Option<GenerateMask>) -> Self {
        Self {
            socket,
            extension,
            generate_mask,
            first_fragment: Cell::new(true),
            compress: Cell::new(false),
            buffered: Cell::new(0),
            queue: RefCell::default(),
            deflating: Cell::new(false),
        }
    }
    /// `close(code, data, mask, cb)`.
    pub fn close(self: &Rc<Self>, code: Option<u16>, reason: &[u8], mask: bool, done: SendCallback) -> Result<()> {
        let data = match code {
            None => Bytes::new(),
            Some(code) if !is_valid_status_code(code) => {
                return Err(Error::type_error("First argument must be a valid error code number"));
            }
            Some(_) if reason.len() > 123 => {
                return Err(Error::range_error("The message must not be greater than 123 bytes"));
            }
            Some(code) => [&code.to_be_bytes()[..], reason].concat().into(),
        };
        self.dispatch_or_queue(data, false, Frame { opcode: 8, fin: true, rsv1: false, mask }, Some(done));
        Ok(())
    }
    /// `ping(data, mask, cb)` (opcode 9) and `pong` (10).
    pub fn control(self: &Rc<Self>, opcode: u8, data: Bytes, mask: bool, done: Option<SendCallback>) -> Result<()> {
        if data.len() > 125 {
            return Err(Error::range_error("The data size must not be greater than 125 bytes"));
        }
        self.dispatch_or_queue(data, false, Frame { opcode, fin: true, rsv1: false, mask }, done);
        Ok(())
    }
    /// `send(data, options, cb)`.
    pub fn send(self: &Rc<Self>, data: Bytes, options: &Send, done: Option<SendCallback>) {
        let mut opcode = if options.binary { 2 } else { 1 };
        let mut rsv1 = options.compress;
        if self.first_fragment.replace(false) {
            rsv1 = rsv1 && self.extension.as_ref().is_none_or(|e| e.worth(data.len()));
            self.compress.set(rsv1);
        } else {
            rsv1 = false;
            opcode = 0;
        }
        if options.fin {
            self.first_fragment.set(true);
        }
        let frame = Frame { opcode, fin: options.fin, rsv1, mask: options.mask };
        self.dispatch_or_queue(data, self.compress.get(), frame, done);
    }
    fn dispatch_or_queue(self: &Rc<Self>, data: Bytes, compress: bool, frame: Frame, done: Option<SendCallback>) {
        let queued = Queued { data, compress, frame, done };
        if self.deflating.get() {
            self.buffered.set(self.buffered.get() + queued.data.len());
            self.queue.borrow_mut().push_back(queued);
        } else {
            self.dispatch(queued);
        }
    }
    fn dispatch(self: &Rc<Self>, queued: Queued) {
        let Queued { data, compress, frame, done } = queued;
        let Some(extension) = self.extension.as_ref().filter(|_| compress) else {
            return self.write(data, &frame, done);
        };
        let length = data.len();
        self.buffered.set(self.buffered.get() + length);
        self.deflating.set(true);
        let this = self.clone();
        extension.compress(data, frame.fin, move |compressed| {
            if this.socket.destroyed() {
                return this.fail(done, &Error::new("The socket was closed while data was being compressed"));
            }
            match compressed {
                Ok(data) => {
                    this.buffered.set(this.buffered.get() - length);
                    this.deflating.set(false);
                    this.write(data, &frame, done);
                    this.dequeue();
                }
                // Only options zlib refuses get here, where Node would throw.
                Err(e) => {
                    this.fail(done, &e);
                    rt::tick::uncaught(&e);
                }
            }
        });
    }
    fn dequeue(self: &Rc<Self>) {
        while !self.deflating.get() {
            let Some(next) = self.queue.borrow_mut().pop_front() else { return };
            self.buffered.set(self.buffered.get() - next.data.len());
            self.dispatch(next);
        }
    }
    /// `callCallbacks`.
    fn fail(&self, done: Option<SendCallback>, error: &Error) {
        let queued: Vec<_> = self.queue.borrow_mut().iter_mut().filter_map(|q| q.done.take()).collect();
        for f in done.into_iter().chain(queued) {
            f(Err(error.clone()));
        }
    }
    /// `sendFrame(Sender.frame(data, options), cb)`.
    fn write(&self, data: Bytes, frame: &Frame, done: Option<SendCallback>) {
        let mut head = Vec::with_capacity(14 + if frame.mask { data.len() } else { 0 });
        head.push(frame.opcode | if frame.fin { 0x80 } else { 0 } | if frame.rsv1 { 0x40 } else { 0 });
        let bit = if frame.mask { 0x80 } else { 0 };
        match data.len() {
            n @ 0..=125 => head.push(bit | n as u8),
            n @ 126..=65535 => {
                head.push(bit | 126);
                head.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                head.push(bit | 127);
                head.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        let done = done.unwrap_or_else(|| Box::new(|_| {}));
        if frame.mask {
            let mut mask = [0; 4];
            match &self.generate_mask {
                Some(f) => f(&mut mask),
                None => mask.copy_from_slice(&rt::crypto::random_bytes(4)),
            }
            head.extend_from_slice(&mask);
            head.extend_from_slice(&data);
            let at = head.len() - data.len();
            apply_mask(&mut head[at..], mask);
            self.socket.write_cb(head, done);
        } else {
            self.socket.cork();
            self.socket.write(head);
            self.socket.write_cb(data, done);
            self.socket.uncork();
        }
    }
}
/// `mask` and `unmask`.
pub(crate) fn apply_mask(data: &mut [u8], mask: [u8; 4]) {
    if mask == [0; 4] {
        return;
    }
    let wide = u64::from_ne_bytes([mask, mask].concat().try_into().unwrap_or_default());
    let mut words = data.chunks_exact_mut(8);
    for word in &mut words {
        let v = u64::from_ne_bytes((&*word).try_into().unwrap_or_default()) ^ wide;
        word.copy_from_slice(&v.to_ne_bytes());
    }
    for (b, m) in words.into_remainder().iter_mut().zip(mask.iter().cycle()) {
        *b ^= m;
    }
}
