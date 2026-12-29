//! The native half (`node_zlib.cc`): one `step` is one call into the library with one output buffer.
use crate::constants::*;
use brotli_decompressor::{BrotliDecompressStream, BrotliResult, BrotliState, HuffmanCode, StandardAlloc};
use libz_sys as z;
use rt_core::{Error, Result};
use std::ffi::CStr;
use std::os::raw::{c_int, c_void};
use zstd_sys as zs;

/// The most input one `step` may be given (zlib counts in 32 bits).
pub(crate) const MAX_WINDOW: usize = 1 << 30;

/// What one library call did.
pub(crate) struct Step {
    pub read: usize,
    pub written: usize,
}

pub(crate) enum Codec {
    Zlib(ZlibCodec),
    BrotliDecode(Box<BrotliState<StandardAlloc, StandardAlloc, StandardAlloc>>),
    ZstdDecode(ZstdDecode),
}

fn coded(message: &str, code: &str, errno: i32) -> Error {
    Error::new(message).with_prop("errno", errno).with_code(code)
}
fn unexpected_end() -> Error {
    coded("unexpected end of file", "Z_BUF_ERROR", Z_BUF_ERROR)
}
fn init_failed(message: &str) -> Error {
    Error::node("Error", "ERR_ZLIB_INITIALIZATION_FAILED", message)
}

impl Codec {
    pub fn new(mode: i32, window_bits: i32, level: i32) -> Result<Self> {
        Ok(match mode {
            BROTLI_DECODE => {
                let a = StandardAlloc::default;
                Codec::BrotliDecode(Box::new(BrotliState::new_strict(a(), a(), a())))
            }
            ZSTD_DECOMPRESS => Codec::ZstdDecode(ZstdDecode::new()?),
            _ => Codec::Zlib(ZlibCodec::new(mode, window_bits, level)?),
        })
    }

    pub fn is_compressor(&self) -> bool {
        matches!(self, Codec::Zlib(c) if c.compress)
    }

    pub fn step(&mut self, flush: i32, input: &[u8], out: &mut [u8]) -> Result<Step> {
        match self {
            Codec::Zlib(c) => c.step(flush, input, out),
            Codec::BrotliDecode(s) => {
                let (mut avail_in, mut read, mut avail_out, mut written, mut total) = (input.len(), 0, out.len(), 0, 0);
                match BrotliDecompressStream(&mut avail_in, &mut read, input, &mut avail_out, &mut written, out, &mut total, s) {
                    BrotliResult::ResultFailure => {
                        let code = s.error_code as i32;
                        Err(coded("Decompression failed", &brotli_error_name(&s.error_code), code))
                    }
                    BrotliResult::NeedsMoreInput if flush == BROTLI_OPERATION_FINISH => Err(unexpected_end()),
                    _ => Ok(Step { read, written }),
                }
            }
            Codec::ZstdDecode(c) => c.step(flush, input, out),
        }
    }

    /// `reset()`: the same parameters, a new stream.
    pub fn reset(&mut self) -> Result<()> {
        match self {
            Codec::Zlib(c) => c.reset(),
            Codec::ZstdDecode(c) => {
                unsafe { zs::ZSTD_DCtx_reset(c.ctx, zs::ZSTD_ResetDirective::ZSTD_reset_session_only) };
                c.frame_done = false;
                c.magic.clear();
                Ok(())
            }
            Codec::BrotliDecode(_) => Err(init_failed("Initialization failed")),
        }
    }
}

/// `ERR_` + `BrotliDecoderErrorString`, whose names start at the underscore: `ERR__ERROR_FORMAT_PADDING_1`.
fn brotli_error_name(code: &impl std::fmt::Debug) -> String {
    format!("{code:?}").replacen("BROTLI_DECODER", "ERR_", 1)
}

// ---------------------------------------------------------------------------------------------
// zlib

pub(crate) struct ZlibCodec {
    // Boxed: zlib's state points back at its z_stream.
    strm: Box<z::z_stream>,
    mode: i32,
    compress: bool,
}
// SAFETY: the stream is only reached through `&mut self`; zlib keeps no thread affinity.
unsafe impl Send for ZlibCodec {}

unsafe extern "C" fn zalloc(_: *mut c_void, items: z::uInt, size: z::uInt) -> *mut c_void {
    unsafe { libc::calloc(items as usize, size as usize) }
}
unsafe extern "C" fn zfree(_: *mut c_void, ptr: *mut c_void) {
    unsafe { libc::free(ptr) }
}

fn zlib_code(err: c_int) -> &'static str {
    crate::code_name(err).unwrap_or("Z_ERRNO")
}

impl ZlibCodec {
    fn new(mode: i32, window_bits: i32, level: i32) -> Result<Self> {
        let window_bits = match mode {
            GZIP | GUNZIP => window_bits + 16,
            DEFLATERAW | INFLATERAW => -window_bits,
            _ => window_bits,
        };
        let compress = matches!(mode, DEFLATE | GZIP | DEFLATERAW);
        let mut strm = Box::new(z::z_stream {
            next_in: std::ptr::null_mut(),
            avail_in: 0,
            total_in: 0,
            next_out: std::ptr::null_mut(),
            avail_out: 0,
            total_out: 0,
            msg: std::ptr::null_mut(),
            state: std::ptr::null_mut(),
            zalloc,
            zfree,
            opaque: std::ptr::null_mut(),
            data_type: 0,
            adler: 0,
            reserved: 0,
        });
        let size = std::mem::size_of::<z::z_stream>() as c_int;
        // SAFETY: a zeroed z_stream with allocators is what both inits ask for.
        let err = unsafe {
            if compress {
                z::deflateInit2_(&mut *strm, level, z::Z_DEFLATED, window_bits, Z_DEFAULT_MEMLEVEL, Z_DEFAULT_STRATEGY, z::zlibVersion(), size)
            } else {
                z::inflateInit2_(&mut *strm, window_bits, z::zlibVersion(), size)
            }
        };
        if err != Z_OK {
            return Err(coded("Init error", zlib_code(err), err));
        }
        Ok(Self { strm, mode, compress })
    }

    fn error(&self, message: &str, err: c_int) -> Error {
        let msg = self.strm.msg;
        let message = if msg.is_null() { message.to_string() } else { unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned() };
        coded(&message, zlib_code(err), err)
    }

    fn reset(&mut self) -> Result<()> {
        let err = unsafe { if self.compress { z::deflateReset(&mut *self.strm) } else { z::inflateReset(&mut *self.strm) } };
        if err != Z_OK {
            return Err(self.error("Failed to reset stream", err));
        }
        Ok(())
    }

    fn step(&mut self, flush: i32, input: &[u8], out: &mut [u8]) -> Result<Step> {
        // Both fit zlib's `uInt`: the caller hands over at most `MAX_WINDOW` bytes at a time.
        let (avail_in, avail_out) = (input.len(), out.len());
        self.strm.next_in = input.as_ptr().cast_mut();
        self.strm.avail_in = avail_in as z::uInt;
        self.strm.next_out = out.as_mut_ptr();
        self.strm.avail_out = avail_out as z::uInt;
        // SAFETY: next_in/next_out cover avail_in/avail_out live bytes for the duration of the calls.
        let err = if self.compress { unsafe { z::deflate(&mut *self.strm, flush) } } else { self.inflate(flush)? };
        match err {
            Z_OK | Z_BUF_ERROR => {
                if self.strm.avail_out != 0 && flush == Z_FINISH {
                    return Err(self.error("unexpected end of file", err));
                }
            }
            Z_STREAM_END => {}
            Z_NEED_DICT => return Err(self.error("Missing dictionary", err)),
            _ => return Err(self.error("Zlib error", err)),
        }
        Ok(Step { read: avail_in - self.strm.avail_in as usize, written: avail_out - self.strm.avail_out as usize })
    }

    fn inflate(&mut self, flush: i32) -> Result<c_int> {
        let mut err = unsafe { z::inflate(&mut *self.strm, flush) };
        // Another gzip member may follow; trailing zero bytes are padding.
        while self.strm.avail_in > 0 && self.mode == GUNZIP && err == Z_STREAM_END && unsafe { *self.strm.next_in } != 0 {
            self.reset()?;
            err = unsafe { z::inflate(&mut *self.strm, flush) };
        }
        Ok(err)
    }
}

impl Drop for ZlibCodec {
    fn drop(&mut self) {
        unsafe {
            if self.compress {
                z::deflateEnd(&mut *self.strm);
            } else {
                z::inflateEnd(&mut *self.strm);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// zstd

fn zstd_error(result: usize) -> Option<Error> {
    unsafe {
        if zs::ZSTD_isError(result) == 0 {
            return None;
        }
        let code = zs::ZSTD_getErrorCode(result);
        let message = CStr::from_ptr(zs::ZSTD_getErrorString(code)).to_string_lossy().into_owned();
        let errno = code as i32;
        Some(coded(&message, crate::zstd_code_name(errno), errno))
    }
}

pub(crate) struct ZstdDecode {
    ctx: *mut zs::ZSTD_DCtx,
    frame_done: bool,
    /// Bytes after a finished frame that so far spell the start of another one.
    magic: Vec<u8>,
}
// SAFETY: contexts are only reached through `&mut self`.
unsafe impl Send for ZstdDecode {}
impl ZstdDecode {
    fn new() -> Result<Self> {
        let ctx = unsafe { zs::ZSTD_createDCtx() };
        if ctx.is_null() {
            return Err(init_failed("Could not initialize zstd instance"));
        }
        Ok(Self { ctx, frame_done: false, magic: Vec::new() })
    }
    fn magic_continues(&self, b: u8) -> bool {
        const FRAME: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
        const SKIPPABLE: [u8; 4] = [0x50, 0x2a, 0x4d, 0x18];
        match self.magic.as_slice() {
            [] => b == FRAME[0] || b & 0xf0 == SKIPPABLE[0],
            m => b == if m[0] == FRAME[0] { FRAME[m.len()] } else { SKIPPABLE[m.len()] },
        }
    }
    fn step(&mut self, flush: i32, input: &[u8], out: &mut [u8]) -> Result<Step> {
        let mut i = zs::ZSTD_inBuffer { src: input.as_ptr().cast(), size: input.len(), pos: 0 };
        let mut o = zs::ZSTD_outBuffer { dst: out.as_mut_ptr().cast(), size: out.len(), pos: 0 };
        loop {
            if self.frame_done {
                while self.magic.len() < 4 && i.pos < input.len() && self.magic_continues(input[i.pos]) {
                    self.magic.push(input[i.pos]);
                    i.pos += 1;
                }
                if self.magic.len() < 4 {
                    break;
                }
                self.frame_done = false;
                let magic = std::mem::take(&mut self.magic);
                let mut m = zs::ZSTD_inBuffer { src: magic.as_ptr().cast(), size: 4, pos: 0 };
                let r = unsafe { zs::ZSTD_decompressStream(self.ctx, &mut o, &mut m) };
                if let Some(e) = zstd_error(r) {
                    return Err(e);
                }
            }
            let r = unsafe { zs::ZSTD_decompressStream(self.ctx, &mut o, &mut i) };
            if let Some(e) = zstd_error(r) {
                return Err(e);
            }
            self.frame_done = r == 0;
            if !self.frame_done || i.pos == input.len() {
                break;
            }
        }
        if flush == ZSTD_e_end && !self.frame_done && o.pos < o.size {
            return Err(unexpected_end());
        }
        Ok(Step { read: i.pos, written: o.pos })
    }
}
impl Drop for ZstdDecode {
    fn drop(&mut self) {
        unsafe { zs::ZSTD_freeDCtx(self.ctx) };
    }
}
