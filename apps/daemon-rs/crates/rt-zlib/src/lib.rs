//! `node:zlib` (Node 24): the one-shot functions, sync and on the thread pool, the streams, and `crc32`.
//! Errors carry Node's `message`, `code` (`Z_DATA_ERROR`, `ERR_BUFFER_TOO_LARGE`, …) and the `errno` prop.
//!
//! `deflateRawSync(data, { level: 1 })` → `zlib::deflate_raw_sync(data, ZlibOptions::level(1))`;
//! `await promisify(deflateRaw)(data)` → `zlib::deflate_raw(data, ZlibOptions::default()).await`;
//! `readable.pipe(createGzip())` → `zlib::create_gzip(ZlibOptions::default())?.pipe(readable)`.
//!
//! Decompression gives the bytes Node gives. Compression gives a valid stream of the same data, NOT the same
//! bytes: Node bundles Chromium's zlib fork, this crate stock zlib (as two Node releases differ from each other).
#![allow(non_upper_case_globals)] // zstd's own constant names
use bytes::Bytes;
use futures::stream::{LocalBoxStream, Stream, StreamExt};
use rt_core::{Error, Result};

mod codec;
pub mod constants;
use codec::{Codec, MAX_WINDOW, Step};
use constants::*;

/// The options object of every function here; `None` is Node's default.
#[derive(Clone, Debug, Default)]
pub struct ZlibOptions {
    /// The flush each write ends with (`Z_NO_FLUSH`; brotli `BROTLI_OPERATION_*`, zstd `ZSTD_e_*`).
    pub flush: Option<i32>,
    /// The flush the end uses (`Z_FINISH`). `Z_SYNC_FLUSH` accepts a truncated input.
    pub finish_flush: Option<i32>,
    /// Most bytes in one output chunk (16 KiB).
    pub chunk_size: Option<usize>,
    /// 8..=15 (15).
    pub window_bits: Option<i32>,
    /// -1..=9 (-1, which is 6).
    pub level: Option<i32>,
    /// 1..=9 (8).
    pub mem_level: Option<i32>,
    /// `Z_DEFAULT_STRATEGY`..=`Z_FIXED`.
    pub strategy: Option<i32>,
    /// A preset dictionary (deflate/inflate and zstd; refused for brotli).
    pub dictionary: Option<Vec<u8>>,
    /// One-shot functions only: more output than this is `ERR_BUFFER_TOO_LARGE`.
    pub max_output_length: Option<u64>,
    /// Bytes after the compressed data are `ERR_TRAILING_JUNK_AFTER_STREAM_END`.
    pub reject_garbage_after_end: bool,
    /// Brotli and zstd: `(BROTLI_PARAM_QUALITY, 5)`, `(ZSTD_c_compressionLevel, 3)`, …
    pub params: Vec<(i32, i32)>,
    /// zstd compression: the total input size.
    pub pledged_src_size: Option<u64>,
}
impl ZlibOptions {
    /// `{ level }`.
    pub fn level(level: i32) -> Self {
        Self { level: Some(level), ..Self::default() }
    }
    /// `{ flush }`.
    pub fn flush(flush: i32) -> Self {
        Self { flush: Some(flush), ..Self::default() }
    }
    /// `{ params }` (brotli, zstd).
    pub fn params(params: &[(i32, i32)]) -> Self {
        Self { params: params.to_vec(), ..Self::default() }
    }
}

/// `crc32(data)`: a string is its UTF-8 bytes.
pub fn crc32(data: impl AsRef<[u8]>) -> u32 {
    crc32_from(data, 0)
}
/// `crc32(data, value)`: continues `value`, the checksum of what came before.
pub fn crc32_from(data: impl AsRef<[u8]>, value: u32) -> u32 {
    data.as_ref().chunks(MAX_WINDOW).fold(value, |crc, part| unsafe { libz_sys::crc32(crc.into(), part.as_ptr(), part.len() as libz_sys::uInt) as u32 })
}

/// `zlib.codes[n]`: `Z_DATA_ERROR` for -3.
pub fn code_name(code: i32) -> Option<&'static str> {
    Some(match code {
        Z_OK => "Z_OK",
        Z_STREAM_END => "Z_STREAM_END",
        Z_NEED_DICT => "Z_NEED_DICT",
        Z_ERRNO => "Z_ERRNO",
        Z_STREAM_ERROR => "Z_STREAM_ERROR",
        Z_DATA_ERROR => "Z_DATA_ERROR",
        Z_MEM_ERROR => "Z_MEM_ERROR",
        Z_BUF_ERROR => "Z_BUF_ERROR",
        Z_VERSION_ERROR => "Z_VERSION_ERROR",
        _ => return None,
    })
}
fn zstd_code_name(code: i32) -> &'static str {
    macro_rules! names {
        ($($name:ident)*) => { match code { $($name => stringify!($name),)* _ => "ZSTD_error_GENERIC" } };
    }
    names!(ZSTD_error_no_error ZSTD_error_GENERIC ZSTD_error_prefix_unknown ZSTD_error_version_unsupported
        ZSTD_error_frameParameter_unsupported ZSTD_error_frameParameter_windowTooLarge ZSTD_error_corruption_detected
        ZSTD_error_checksum_wrong ZSTD_error_literals_headerWrong ZSTD_error_dictionary_corrupted ZSTD_error_dictionary_wrong
        ZSTD_error_dictionaryCreation_failed ZSTD_error_parameter_unsupported ZSTD_error_parameter_combination_unsupported
        ZSTD_error_parameter_outOfBound ZSTD_error_tableLog_tooLarge ZSTD_error_maxSymbolValue_tooLarge
        ZSTD_error_maxSymbolValue_tooSmall ZSTD_error_stabilityCondition_notRespected ZSTD_error_stage_wrong
        ZSTD_error_init_missing ZSTD_error_memory_allocation ZSTD_error_workSpace_tooSmall ZSTD_error_dstSize_tooSmall
        ZSTD_error_srcSize_wrong ZSTD_error_dstBuffer_null ZSTD_error_noForwardProgress_destFull
        ZSTD_error_noForwardProgress_inputEmpty)
}

fn trailing_junk() -> Error {
    Error::type_error("Trailing junk found after the end of the compressed stream").with_code("ERR_TRAILING_JUNK_AFTER_STREAM_END")
}
fn too_large(max: u64) -> Error {
    Error::range_error(format!("Cannot create a Buffer larger than {max} bytes")).with_code("ERR_BUFFER_TOO_LARGE")
}
fn out_of_range(name: &str, range: &str, received: impl std::fmt::Display) -> Error {
    Error::range_error(format!("The value of \"{name}\" is out of range. It must be {range}. Received {received}")).with_code("ERR_OUT_OF_RANGE")
}
fn ranged(value: Option<i32>, name: &str, low: i32, high: i32, default: i32) -> Result<i32> {
    match value {
        None => Ok(default),
        Some(v) if (low..=high).contains(&v) => Ok(v),
        Some(v) => Err(out_of_range(name, &format!(">= {low} and <= {high}"), v)),
    }
}
/// The stronger of two flushes.
fn max_flush(a: i32, b: i32) -> i32 {
    let rank = |f: i32| [Z_NO_FLUSH, Z_BLOCK, Z_PARTIAL_FLUSH, Z_SYNC_FLUSH, Z_FULL_FLUSH, Z_FINISH].iter().position(|x| *x == f);
    if rank(a) > rank(b) { a } else { b }
}

/// A `Gzip`, `Gunzip`, `Deflate`, … stream. Feed it with [`pipe`](Self::pipe), or by hand with
/// [`write`](Self::write), [`flush`](Self::flush) and [`end`](Self::end), which return the chunks a
/// `data` listener would get.
pub struct Zlib {
    codec: Codec,
    out: Vec<u8>,
    out_offset: usize,
    flush: i32,
    finish_flush: i32,
    full_flush: i32,
    flush_bound: i32,
    level: i32,
    strategy: i32,
    max_output_length: u64,
    reject_garbage: bool,
    bytes_written: u64,
    ended: bool,
    failed: Option<Error>,
}

/// One chunk on its way through the codec.
struct Input<B> {
    data: B,
    at: usize,
    flush: i32,
    done: bool,
}
impl<B: AsRef<[u8]>> Input<B> {
    fn new(data: B, flush: i32) -> Self {
        Self { data, at: 0, flush, done: false }
    }
}

impl Zlib {
    fn new(mode: i32, mut opts: ZlibOptions) -> Result<Self> {
        let (brotli, zstd) = (matches!(mode, BROTLI_ENCODE | BROTLI_DECODE), matches!(mode, ZSTD_COMPRESS | ZSTD_DECOMPRESS));
        let (mut window_bits, mut level, mut mem_level, mut strategy) = (Z_DEFAULT_WINDOWBITS, Z_DEFAULT_COMPRESSION, Z_DEFAULT_MEMLEVEL, Z_DEFAULT_STRATEGY);
        if brotli || zstd {
            let max = if brotli { BROTLI_PARAM_NDIRECT } else if mode == ZSTD_COMPRESS { ZSTD_c_overlapLog } else { ZSTD_d_windowLogMax };
            for (i, (key, _)) in opts.params.iter().enumerate() {
                if !(0..=max).contains(key) || opts.params[..i].iter().any(|(k, _)| k == key) {
                    let (kind, code) = if brotli { ("Brotli", "ERR_BROTLI_INVALID_PARAM") } else { ("zstd", "ERR_ZSTD_INVALID_PARAM") };
                    return Err(Error::range_error(format!("{key} is not a valid {kind} parameter")).with_code(code));
                }
            }
            // An object with integer keys enumerates them ascending.
            opts.params.sort_by_key(|(k, _)| *k);
            if brotli && opts.dictionary.is_some() {
                return Err(Error::new("Brotli dictionaries are not supported").with_code("ERR_ZLIB_INITIALIZATION_FAILED"));
            }
        } else {
            if mode == DEFLATERAW && opts.window_bits == Some(8) {
                opts.window_bits = Some(9);
            }
            window_bits = if matches!(mode, INFLATE | GUNZIP | UNZIP) && matches!(opts.window_bits, None | Some(0)) {
                // The size the stream's own header names.
                0
            } else {
                ranged(opts.window_bits, "options.windowBits", Z_MIN_WINDOWBITS + i32::from(mode == GZIP), Z_MAX_WINDOWBITS, Z_DEFAULT_WINDOWBITS)?
            };
            level = ranged(opts.level, "options.level", Z_MIN_LEVEL, Z_MAX_LEVEL, level)?;
            mem_level = ranged(opts.mem_level, "options.memLevel", Z_MIN_MEMLEVEL, Z_MAX_MEMLEVEL, mem_level)?;
            strategy = ranged(opts.strategy, "options.strategy", Z_DEFAULT_STRATEGY, Z_FIXED, strategy)?;
        }
        let codec = Codec::new(mode, window_bits, level, mem_level, strategy, &opts)?;
        let chunk_size = opts.chunk_size.unwrap_or(Z_DEFAULT_CHUNK as usize);
        if chunk_size < Z_MIN_CHUNK as usize {
            return Err(out_of_range("options.chunkSize", &format!(">= {Z_MIN_CHUNK}"), chunk_size));
        }
        let (flush, finish, full_flush, flush_bound) = if brotli {
            (BROTLI_OPERATION_PROCESS, BROTLI_OPERATION_FINISH, BROTLI_OPERATION_FLUSH, BROTLI_OPERATION_EMIT_METADATA)
        } else if zstd {
            (ZSTD_e_continue, ZSTD_e_end, ZSTD_e_flush, ZSTD_e_end)
        } else {
            (Z_NO_FLUSH, Z_FINISH, Z_FULL_FLUSH, Z_BLOCK)
        };
        let flush = ranged(opts.flush, "options.flush", 0, flush_bound, flush)?;
        let finish_flush = ranged(opts.finish_flush, "options.finishFlush", 0, flush_bound, finish)?;
        const MAX_LENGTH: u64 = (1 << 53) - 1;
        let max_output_length = opts.max_output_length.unwrap_or(MAX_LENGTH);
        if !(1..=MAX_LENGTH).contains(&max_output_length) {
            return Err(out_of_range("options.maxOutputLength", &format!(">= 1 and <= {MAX_LENGTH}"), max_output_length));
        }
        Ok(Self {
            codec,
            out: vec![0; chunk_size],
            out_offset: 0,
            flush,
            finish_flush,
            full_flush,
            flush_bound,
            level,
            strategy,
            max_output_length,
            reject_garbage: opts.reject_garbage_after_end,
            bytes_written: 0,
            ended: false,
            failed: None,
        })
    }

    /// Compressed or plain bytes taken in so far (`bytesWritten`).
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }
    /// Whether the output is complete: `end` ran, or the compressed data ended before its input did.
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// One library call: some output, or nothing once `input.done`.
    fn step<B: AsRef<[u8]>>(&mut self, input: &mut Input<B>) -> Result<Option<Bytes>> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        if self.ended {
            input.done = true;
            return Ok(None);
        }
        let rest = input.data.as_ref().get(input.at..).unwrap_or_default();
        let window = &rest[..rest.len().min(MAX_WINDOW)];
        let last = window.len() == rest.len();
        let room = &mut self.out[self.out_offset..];
        let room_len = room.len();
        let Step { read, written } = match self.codec.step(if last { input.flush } else { 0 }, window, room) {
            Ok(step) => step,
            Err(e) => {
                self.failed = Some(e.clone());
                return Err(e);
            }
        };
        input.at += read;
        self.bytes_written += read as u64;
        let chunk = (written > 0).then(|| Bytes::copy_from_slice(&room[..written]));
        self.out_offset = if written == room_len { 0 } else { self.out_offset + written };
        // A full buffer means there may be more; anything else means the library is done with the input.
        if written < room_len {
            if read < window.len() {
                input.done = true;
                if self.reject_garbage {
                    self.failed = Some(trailing_junk());
                    if chunk.is_none() {
                        return Err(trailing_junk());
                    }
                }
                self.ended = !self.reject_garbage;
            } else {
                input.done = last;
            }
        }
        Ok(chunk)
    }
    fn run(&mut self, data: &[u8], flush: i32) -> Result<Vec<Bytes>> {
        let mut input = Input::new(data, flush);
        let mut chunks = Vec::new();
        while !input.done {
            chunks.extend(self.step(&mut input)?);
        }
        self.failed.clone().map_or(Ok(chunks), Err)
    }

    /// `write(chunk)`: the output it made (often none: compression holds data back until a flush).
    pub fn write(&mut self, chunk: impl AsRef<[u8]>) -> Result<Vec<Bytes>> {
        self.run(chunk.as_ref(), self.flush)
    }
    /// `write(chunk)` for a `data` listener that may have had enough: `each` gets every chunk as it is made, and the
    /// rest is never made once it returns false. False when it was stopped.
    pub fn write_each(&mut self, chunk: impl AsRef<[u8]>, mut each: impl FnMut(Bytes) -> bool) -> Result<bool> {
        let mut input = Input::new(chunk.as_ref(), self.flush);
        while !input.done {
            if let Some(out) = self.step(&mut input)?
                && !each(out)
            {
                return Ok(false);
            }
        }
        self.failed.clone().map_or(Ok(true), Err)
    }
    /// `flush(kind)`; `None` is a full flush.
    pub fn flush(&mut self, kind: Option<i32>) -> Result<Vec<Bytes>> {
        let kind = ranged(kind, "kind", 0, self.flush_bound, self.full_flush)?;
        self.run(&[], kind)
    }
    /// `end(chunk)`: the rest of the output, trailer included. Truncated compressed input fails here.
    pub fn end(&mut self, chunk: impl AsRef<[u8]>) -> Result<Vec<Bytes>> {
        let chunks = self.run(chunk.as_ref(), max_flush(self.flush, self.finish_flush))?;
        self.ended = true;
        Ok(chunks)
    }
    /// `params(level, strategy)`: flushes what it has, then changes them.
    pub fn params(&mut self, level: i32, strategy: i32) -> Result<Vec<Bytes>> {
        ranged(Some(level), "level", Z_MIN_LEVEL, Z_MAX_LEVEL, 0)?;
        ranged(Some(strategy), "strategy", Z_DEFAULT_STRATEGY, Z_FIXED, 0)?;
        if (self.level, self.strategy) == (level, strategy) {
            return Ok(Vec::new());
        }
        let chunks = self.run(&[], Z_SYNC_FLUSH)?;
        self.codec.params(level, strategy)?;
        (self.level, self.strategy) = (level, strategy);
        Ok(chunks)
    }
    /// `reset()`: the codec starts over with the same options.
    pub fn reset(&mut self) -> Result<()> {
        self.codec.reset()
    }

    /// `source.pipe(this)`: the transformed stream. It pulls (backpressure reaches `source`), hands large
    /// compression steps to the thread pool, forwards `source`'s error, and ends after its own first error.
    pub fn pipe<S>(self, source: S) -> LocalBoxStream<'static, Result<Bytes>>
    where
        S: Stream<Item = Result<Bytes>> + 'static,
    {
        struct Piped<S> {
            zlib: Option<Zlib>,
            source: std::pin::Pin<Box<S>>,
            input: Option<Input<Bytes>>,
            ending: bool,
        }
        async fn next<S: Stream<Item = Result<Bytes>>>(p: &mut Piped<S>) -> Result<Option<Bytes>> {
            loop {
                let Some(zlib) = p.zlib.as_mut() else { return Ok(None) };
                let Some(input) = p.input.as_mut() else {
                    if p.ending || zlib.ended {
                        return Ok(None);
                    }
                    p.input = Some(match p.source.next().await {
                        Some(chunk) => Input::new(chunk?, zlib.flush),
                        None => {
                            p.ending = true;
                            Input::new(Bytes::new(), max_flush(zlib.flush, zlib.finish_flush))
                        }
                    });
                    continue;
                };
                // Ready inputs must not keep the event loop from everything else.
                tokio::task::coop::consume_budget().await;
                const INLINE: usize = 4096;
                let chunk = if zlib.codec.is_compressor() && input.data.len() - input.at > INLINE {
                    let (Some(mut zlib), Some(mut input)) = (p.zlib.take(), p.input.take()) else { return Ok(None) };
                    let (zlib, input, chunk) = rt_core::blocking(move || {
                        let chunk = zlib.step(&mut input);
                        Ok((zlib, input, chunk))
                    })
                    .await?;
                    p.zlib = Some(zlib);
                    p.input = Some(input);
                    chunk?
                } else {
                    zlib.step(input)?
                };
                if p.input.as_ref().is_some_and(|i| i.done) {
                    p.input = None;
                }
                if chunk.is_some() {
                    return Ok(chunk);
                }
            }
        }
        let piped = Piped { zlib: Some(self), source: Box::pin(source), input: None, ending: false };
        futures::stream::unfold(Some(piped), |state| async move {
            let mut p = state?;
            match next(&mut p).await {
                Ok(Some(chunk)) => Some((Ok(chunk), Some(p))),
                Ok(None) => p.zlib.and_then(|z| z.failed).map(|e| (Err(e), None)),
                Err(e) => Some((Err(e), None)),
            }
        })
        .boxed_local()
    }

    fn sync(mut self, data: &[u8]) -> Result<Vec<u8>> {
        let size = self.out.len();
        let mut out = Vec::new();
        let mut at = 0;
        loop {
            let rest = &data[at..];
            let window = &rest[..rest.len().min(MAX_WINDOW)];
            let last = window.len() == rest.len();
            let len = out.len();
            out.resize(len + size, 0);
            let Step { read, written } = self.codec.step(if last { self.finish_flush } else { 0 }, window, &mut out[len..])?;
            out.truncate(len + written);
            at += read;
            if out.len() as u64 > self.max_output_length {
                return Err(too_large(self.max_output_length));
            }
            if written < size {
                if read < window.len() {
                    return if self.reject_garbage { Err(trailing_junk()) } else { Ok(out) };
                }
                if last {
                    return Ok(out);
                }
            }
        }
    }
}

macro_rules! modes {
    ($($mode:ident $create:ident $asynchronous:ident $sync:ident $class:literal;)*) => {$(
        #[doc = concat!("`create", $class, "(options)`.")]
        pub fn $create(options: ZlibOptions) -> Result<Zlib> {
            Zlib::new($mode, options)
        }
        #[doc = concat!("The one-shot function of `", $class, "`, on the calling thread (`…Sync`).")]
        pub fn $sync(data: impl AsRef<[u8]>, options: ZlibOptions) -> Result<Vec<u8>> {
            Zlib::new($mode, options)?.sync(data.as_ref())
        }
        #[doc = concat!("The one-shot function of `", $class, "`, on the thread pool.")]
        pub async fn $asynchronous(data: impl AsRef<[u8]> + Send + 'static, options: ZlibOptions) -> Result<Vec<u8>> {
            let zlib = Zlib::new($mode, options)?;
            rt_core::blocking(move || zlib.sync(data.as_ref())).await
        }
    )*};
}
modes! {
    DEFLATE create_deflate deflate deflate_sync "Deflate";
    INFLATE create_inflate inflate inflate_sync "Inflate";
    GZIP create_gzip gzip gzip_sync "Gzip";
    GUNZIP create_gunzip gunzip gunzip_sync "Gunzip";
    DEFLATERAW create_deflate_raw deflate_raw deflate_raw_sync "DeflateRaw";
    INFLATERAW create_inflate_raw inflate_raw inflate_raw_sync "InflateRaw";
    UNZIP create_unzip unzip unzip_sync "Unzip";
    BROTLI_ENCODE create_brotli_compress brotli_compress brotli_compress_sync "BrotliCompress";
    BROTLI_DECODE create_brotli_decompress brotli_decompress brotli_decompress_sync "BrotliDecompress";
    ZSTD_COMPRESS create_zstd_compress zstd_compress zstd_compress_sync "ZstdCompress";
    ZSTD_DECOMPRESS create_zstd_decompress zstd_decompress zstd_decompress_sync "ZstdDecompress";
}
