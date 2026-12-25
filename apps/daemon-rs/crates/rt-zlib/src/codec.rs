//! The native half (`node_zlib.cc`): one `step` is one call into the library with one output buffer.
use crate::constants::*;
use crate::{ZlibOptions, trailing_junk};
use brotli::enc::StandardAlloc;
use brotli::enc::encode::{BrotliEncoderOperation, BrotliEncoderParameter, BrotliEncoderStateStruct};
use brotli_decompressor::{BrotliDecompressStream, BrotliResult, BrotliState, HuffmanCode};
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
    BrotliEncode(Box<BrotliEncoderStateStruct<StandardAlloc>>),
    BrotliDecode(Box<BrotliState<StandardAlloc, StandardAlloc, StandardAlloc>>),
    ZstdEncode(ZstdEncode),
    ZstdDecode(ZstdDecode),
}

fn coded(message: &str, code: &str, errno: i32) -> Error {
    Error::new(message).with_code(code).with_prop("errno", errno)
}
fn unexpected_end() -> Error {
    coded("unexpected end of file", "Z_BUF_ERROR", Z_BUF_ERROR)
}
fn init_failed(message: &str) -> Error {
    Error::new(message).with_code("ERR_ZLIB_INITIALIZATION_FAILED")
}

impl Codec {
    pub fn new(mode: i32, window_bits: i32, level: i32, mem_level: i32, strategy: i32, opts: &ZlibOptions) -> Result<Self> {
        Ok(match mode {
            BROTLI_ENCODE => {
                let mut s = BrotliEncoderStateStruct::new(StandardAlloc::default());
                for &(key, value) in &opts.params {
                    use BrotliEncoderParameter::*;
                    let p = match key {
                        0 => BROTLI_PARAM_MODE,
                        1 => BROTLI_PARAM_QUALITY,
                        2 => BROTLI_PARAM_LGWIN,
                        3 => BROTLI_PARAM_LGBLOCK,
                        4 => BROTLI_PARAM_DISABLE_LITERAL_CONTEXT_MODELING,
                        5 => BROTLI_PARAM_SIZE_HINT,
                        6 => BROTLI_PARAM_LARGE_WINDOW,
                        // NPOSTFIX and NDIRECT only tune the encoder's distance coding; this encoder picks its own.
                        _ => continue,
                    };
                    if !s.set_parameter(p, value as u32) {
                        return Err(init_failed("Initialization failed"));
                    }
                }
                Codec::BrotliEncode(Box::new(s))
            }
            BROTLI_DECODE => {
                let a = StandardAlloc::default;
                let mut s = BrotliState::new_strict(a(), a(), a());
                for &(key, value) in &opts.params {
                    match key {
                        BROTLI_DECODER_PARAM_DISABLE_RING_BUFFER_REALLOCATION => {}
                        BROTLI_DECODER_PARAM_LARGE_WINDOW => s.large_window = value != 0,
                        _ => return Err(init_failed("Initialization failed")),
                    }
                }
                Codec::BrotliDecode(Box::new(s))
            }
            ZSTD_COMPRESS => Codec::ZstdEncode(ZstdEncode::new(opts)?),
            ZSTD_DECOMPRESS => Codec::ZstdDecode(ZstdDecode::new(opts)?),
            _ => Codec::Zlib(ZlibCodec::new(mode, window_bits, level, mem_level, strategy, opts)?),
        })
    }

    pub fn is_compressor(&self) -> bool {
        match self {
            Codec::Zlib(c) => c.compress,
            Codec::BrotliEncode(_) | Codec::ZstdEncode(_) => true,
            _ => false,
        }
    }

    pub fn step(&mut self, flush: i32, input: &[u8], out: &mut [u8]) -> Result<Step> {
        match self {
            Codec::Zlib(c) => c.step(flush, input, out),
            Codec::BrotliEncode(s) => {
                let op = match flush {
                    BROTLI_OPERATION_PROCESS => BrotliEncoderOperation::BROTLI_OPERATION_PROCESS,
                    BROTLI_OPERATION_FLUSH => BrotliEncoderOperation::BROTLI_OPERATION_FLUSH,
                    BROTLI_OPERATION_FINISH => BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
                    _ => BrotliEncoderOperation::BROTLI_OPERATION_EMIT_METADATA,
                };
                let (mut avail_in, mut read, mut avail_out, mut written) = (input.len(), 0, out.len(), 0);
                if !s.compress_stream(op, &mut avail_in, input, &mut read, &mut avail_out, out, &mut written, &mut None, &mut |_, _, _, _| ()) {
                    return Err(coded("Compression failed", "ERR_BROTLI_COMPRESSION_FAILED", -1));
                }
                Ok(Step { read, written })
            }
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
            Codec::ZstdEncode(c) => c.step(flush, input, out),
            Codec::ZstdDecode(c) => c.step(flush, input, out),
        }
    }

    /// `reset()`: the same parameters, a new stream.
    pub fn reset(&mut self) -> Result<()> {
        match self {
            Codec::Zlib(c) => c.reset(),
            Codec::ZstdEncode(c) => {
                unsafe { zs::ZSTD_CCtx_reset(c.ctx, zs::ZSTD_ResetDirective::ZSTD_reset_session_only) };
                Ok(())
            }
            Codec::ZstdDecode(c) => {
                unsafe { zs::ZSTD_DCtx_reset(c.ctx, zs::ZSTD_ResetDirective::ZSTD_reset_session_only) };
                c.frame_done = false;
                c.magic.clear();
                Ok(())
            }
            Codec::BrotliEncode(_) | Codec::BrotliDecode(_) => Err(init_failed("Initialization failed")),
        }
    }

    pub fn params(&mut self, level: i32, strategy: i32) -> Result<()> {
        match self {
            Codec::Zlib(c) if c.compress => {
                let err = unsafe { z::deflateParams(&mut *c.strm, level, strategy) };
                if err != Z_OK && err != Z_BUF_ERROR {
                    return Err(c.error("Failed to set parameters", err));
                }
                Ok(())
            }
            _ => Ok(()),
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
    dictionary: Vec<u8>,
    reject_garbage: bool,
    gzip_id_bytes_read: u8,
    /// `Failed to set dictionary` waits for the first write, as in Node.
    pending: Option<Error>,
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
    fn new(mode: i32, window_bits: i32, level: i32, mem_level: i32, strategy: i32, opts: &ZlibOptions) -> Result<Self> {
        let window_bits = match mode {
            GZIP | GUNZIP => window_bits + 16,
            UNZIP => window_bits + 32,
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
                z::deflateInit2_(&mut *strm, level, z::Z_DEFLATED, window_bits, mem_level, strategy, z::zlibVersion(), size)
            } else {
                z::inflateInit2_(&mut *strm, window_bits, z::zlibVersion(), size)
            }
        };
        if err != Z_OK {
            return Err(coded("Init error", zlib_code(err), err));
        }
        let mut codec = Self {
            strm,
            mode,
            compress,
            dictionary: opts.dictionary.clone().unwrap_or_default(),
            reject_garbage: opts.reject_garbage_after_end,
            gzip_id_bytes_read: 0,
            pending: None,
        };
        codec.pending = codec.set_dictionary().err();
        Ok(codec)
    }

    fn error(&self, message: &str, err: c_int) -> Error {
        let msg = self.strm.msg;
        let message = if msg.is_null() { message.to_string() } else { unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned() };
        coded(&message, zlib_code(err), err)
    }

    fn set_dictionary(&mut self) -> Result<()> {
        if self.dictionary.is_empty() {
            return Ok(());
        }
        let (dict, len) = (self.dictionary.as_ptr(), self.dictionary.len() as z::uInt);
        let err = match self.mode {
            DEFLATE | DEFLATERAW => unsafe { z::deflateSetDictionary(&mut *self.strm, dict, len) },
            INFLATERAW => unsafe { z::inflateSetDictionary(&mut *self.strm, dict, len) },
            _ => Z_OK,
        };
        if err != Z_OK { Err(self.error("Failed to set dictionary", err)) } else { Ok(()) }
    }

    fn reset(&mut self) -> Result<()> {
        let err = unsafe { if self.compress { z::deflateReset(&mut *self.strm) } else { z::inflateReset(&mut *self.strm) } };
        if err != Z_OK {
            return Err(self.error("Failed to reset stream", err));
        }
        self.set_dictionary()
    }

    fn step(&mut self, flush: i32, input: &[u8], out: &mut [u8]) -> Result<Step> {
        if let Some(e) = self.pending.take() {
            return Err(e);
        }
        // Both fit zlib's `uInt`: the caller hands over at most `MAX_WINDOW` bytes at a time.
        let (avail_in, avail_out) = (input.len(), out.len());
        self.strm.next_in = input.as_ptr().cast_mut();
        self.strm.avail_in = avail_in as z::uInt;
        self.strm.next_out = out.as_mut_ptr();
        self.strm.avail_out = avail_out as z::uInt;
        // SAFETY: next_in/next_out cover avail_in/avail_out live bytes for the duration of the calls.
        let err = if self.compress { unsafe { z::deflate(&mut *self.strm, flush) } } else { self.inflate(flush, input)? };
        match err {
            Z_OK | Z_BUF_ERROR => {
                if self.strm.avail_out != 0 && flush == Z_FINISH {
                    return Err(self.error("unexpected end of file", err));
                }
            }
            Z_STREAM_END => {}
            Z_NEED_DICT if self.dictionary.is_empty() => return Err(self.error("Missing dictionary", err)),
            Z_NEED_DICT => return Err(self.error("Bad dictionary", err)),
            _ => return Err(self.error("Zlib error", err)),
        }
        Ok(Step { read: avail_in - self.strm.avail_in as usize, written: avail_out - self.strm.avail_out as usize })
    }

    fn inflate(&mut self, flush: i32, input: &[u8]) -> Result<c_int> {
        if self.mode == UNZIP {
            let mut at = 0;
            if self.gzip_id_bytes_read == 0
                && let Some(&b) = input.first()
            {
                if b == 0x1f {
                    self.gzip_id_bytes_read = 1;
                    at = 1;
                } else {
                    self.mode = INFLATE;
                }
            }
            if self.mode == UNZIP
                && self.gzip_id_bytes_read == 1
                && let Some(&b) = input.get(at)
            {
                self.mode = if b == 0x8b { GUNZIP } else { INFLATE };
            }
        }
        let mut err = unsafe { z::inflate(&mut *self.strm, flush) };
        if self.mode != INFLATERAW && err == Z_NEED_DICT && !self.dictionary.is_empty() {
            err = unsafe { z::inflateSetDictionary(&mut *self.strm, self.dictionary.as_ptr(), self.dictionary.len() as z::uInt) };
            if err == Z_OK {
                err = unsafe { z::inflate(&mut *self.strm, flush) };
            } else if err == Z_DATA_ERROR {
                err = Z_NEED_DICT;
            }
        }
        // Another gzip member may follow; trailing zero bytes are padding.
        while self.strm.avail_in > 0 && self.mode == GUNZIP && err == Z_STREAM_END && !self.reject_garbage && unsafe { *self.strm.next_in } != 0 {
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

pub(crate) struct ZstdEncode {
    ctx: *mut zs::ZSTD_CCtx,
    /// The promised input size, until the first write: libzstd forgets it when that write is also the last.
    pledged: Option<u64>,
}
// SAFETY: contexts are only reached through `&mut self`.
unsafe impl Send for ZstdEncode {}
impl ZstdEncode {
    fn new(opts: &ZlibOptions) -> Result<Self> {
        unsafe {
            let ctx = zs::ZSTD_createCCtx();
            if ctx.is_null() {
                return Err(init_failed("Could not initialize zstd instance"));
            }
            let this = Self { ctx, pledged: opts.pledged_src_size };
            for &(key, value) in &opts.params {
                // SAFETY: the C enum is an int; an unknown value would be undefined, so only the known keys pass.
                let Some(p) = zstd_c_parameter(key) else { return Err(init_failed("Setting parameter failed")) };
                if zs::ZSTD_isError(zs::ZSTD_CCtx_setParameter(ctx, p, value)) != 0 {
                    return Err(init_failed("Setting parameter failed"));
                }
            }
            if let Some(size) = opts.pledged_src_size
                && zs::ZSTD_isError(zs::ZSTD_CCtx_setPledgedSrcSize(ctx, size)) != 0
            {
                return Err(init_failed("Could not set pledged src size"));
            }
            if let Some(d) = opts.dictionary.as_deref().filter(|d| !d.is_empty())
                && zs::ZSTD_isError(zs::ZSTD_CCtx_loadDictionary(ctx, d.as_ptr().cast(), d.len())) != 0
            {
                return Err(init_failed("Failed to load zstd dictionary"));
            }
            Ok(this)
        }
    }
    fn step(&mut self, flush: i32, input: &[u8], out: &mut [u8]) -> Result<Step> {
        if self.pledged.take().is_some_and(|size| flush == ZSTD_e_end && size != input.len() as u64) {
            return Err(coded("Src size is incorrect", "ZSTD_error_srcSize_wrong", ZSTD_error_srcSize_wrong));
        }
        let mut i = zs::ZSTD_inBuffer { src: input.as_ptr().cast(), size: input.len(), pos: 0 };
        let mut o = zs::ZSTD_outBuffer { dst: out.as_mut_ptr().cast(), size: out.len(), pos: 0 };
        let end = match flush {
            ZSTD_e_continue => zs::ZSTD_EndDirective::ZSTD_e_continue,
            ZSTD_e_flush => zs::ZSTD_EndDirective::ZSTD_e_flush,
            _ => zs::ZSTD_EndDirective::ZSTD_e_end,
        };
        let r = unsafe { zs::ZSTD_compressStream2(self.ctx, &mut o, &mut i, end) };
        zstd_error(r).map_or(Ok(Step { read: i.pos, written: o.pos }), Err)
    }
}
impl Drop for ZstdEncode {
    fn drop(&mut self) {
        unsafe { zs::ZSTD_freeCCtx(self.ctx) };
    }
}

fn zstd_c_parameter(key: i32) -> Option<zs::ZSTD_cParameter> {
    macro_rules! known {
        ($($name:ident)*) => { match key { $($name => zs::ZSTD_cParameter::$name,)* _ => return None } };
    }
    Some(known!(ZSTD_c_compressionLevel ZSTD_c_windowLog ZSTD_c_hashLog ZSTD_c_chainLog ZSTD_c_searchLog ZSTD_c_minMatch
        ZSTD_c_targetLength ZSTD_c_strategy ZSTD_c_enableLongDistanceMatching ZSTD_c_ldmHashLog ZSTD_c_ldmMinMatch
        ZSTD_c_ldmBucketSizeLog ZSTD_c_ldmHashRateLog ZSTD_c_contentSizeFlag ZSTD_c_checksumFlag ZSTD_c_dictIDFlag
        ZSTD_c_nbWorkers ZSTD_c_jobSize ZSTD_c_overlapLog))
}

pub(crate) struct ZstdDecode {
    ctx: *mut zs::ZSTD_DCtx,
    frame_done: bool,
    /// Bytes after a finished frame that so far spell the start of another one.
    magic: Vec<u8>,
    reject_garbage: bool,
}
// SAFETY: contexts are only reached through `&mut self`.
unsafe impl Send for ZstdDecode {}
impl ZstdDecode {
    fn new(opts: &ZlibOptions) -> Result<Self> {
        unsafe {
            let ctx = zs::ZSTD_createDCtx();
            if ctx.is_null() {
                return Err(init_failed("Could not initialize zstd instance"));
            }
            let this = Self { ctx, frame_done: false, magic: Vec::new(), reject_garbage: opts.reject_garbage_after_end };
            for &(key, value) in &opts.params {
                if key != ZSTD_d_windowLogMax || zs::ZSTD_isError(zs::ZSTD_DCtx_setParameter(ctx, zs::ZSTD_dParameter::ZSTD_d_windowLogMax, value)) != 0 {
                    return Err(init_failed("Setting parameter failed"));
                }
            }
            if let Some(d) = opts.dictionary.as_deref().filter(|d| !d.is_empty())
                && zs::ZSTD_isError(zs::ZSTD_DCtx_loadDictionary(ctx, d.as_ptr().cast(), d.len())) != 0
            {
                return Err(init_failed("Failed to load zstd dictionary"));
            }
            Ok(this)
        }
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
                    if flush == ZSTD_e_end && !self.magic.is_empty() && self.reject_garbage {
                        return Err(trailing_junk());
                    }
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
