//! `DataView`, `Uint8Array` and `TextDecoder` as hyparquet reads through them, with V8's error text.
use bytes::Bytes;
use rt_core::{Error, Result};
use std::rc::Rc;

pub(crate) fn outside() -> Error {
    Error::range_error("Offset is outside the bounds of the DataView")
}
pub(crate) fn bad_length(length: i64) -> Error {
    Error::range_error(format!("Invalid typed array length: {length}"))
}
pub(crate) fn bad_array() -> Error {
    Error::range_error("Invalid array length")
}
/// Levels of anything nested that are read: more than a real file has, and less than a small stack holds.
pub(crate) const MAX_DEPTH: usize = 200;
pub(crate) fn too_deep() -> Error {
    Error::range_error("Maximum call stack size exceeded")
}
pub(crate) fn mixed_bigint() -> Error {
    Error::type_error("Cannot mix BigInt and other types, use explicit conversions")
}
pub(crate) fn undefined_read(property: &str) -> Error {
    Error::type_error(format!("Cannot read properties of undefined (reading '{property}')"))
}
pub(crate) fn null_read(property: &str) -> Error {
    Error::type_error(format!("Cannot read properties of null (reading '{property}')"))
}

/// More values than any page holds: a corrupt count, which JS would run out of memory on.
const MAX_VALUES: i64 = 1 << 27;
/// `new Array(n)`'s length.
pub(crate) fn array_length(n: i64) -> Result<usize> {
    if (0..=MAX_VALUES).contains(&n) { Ok(n as usize) } else { Err(bad_array()) }
}

/// A `Uint8Array` over a larger buffer.
#[derive(Clone)]
pub(crate) struct View {
    pub buffer: Bytes,
    pub start: usize,
    pub length: usize,
}
impl View {
    pub fn bytes(&self) -> &[u8] {
        &self.buffer[self.start..self.start + self.length]
    }
    /// `subarray(at)`.
    pub fn from(&self, at: i64) -> View {
        let length = self.length as i64;
        let at = (if at < 0 { (length + at).max(0) } else { at.min(length) }) as usize;
        View { buffer: self.buffer.clone(), start: self.start + at, length: self.length - at }
    }
}
impl From<Vec<u8>> for View {
    fn from(bytes: Vec<u8>) -> View {
        View { length: bytes.len(), buffer: bytes.into(), start: 0 }
    }
}

/// A `DataReader`: a view of `buffer` from `start` to its end, and the position in it.
pub(crate) struct Reader {
    pub buffer: Bytes,
    pub start: usize,
    /// The view's own length: raw byte ranges may go past it, up to the buffer's end, as in JS.
    pub length: i64,
    pub offset: i64,
}
impl Reader {
    pub fn new(buffer: Bytes) -> Reader {
        Reader { length: buffer.len() as i64, buffer, start: 0, offset: 0 }
    }
    pub fn of(view: &View) -> Reader {
        Reader { length: view.length as i64, buffer: view.buffer.clone(), start: view.start, offset: 0 }
    }
    fn array<const N: usize>(&self, at: i64) -> Result<[u8; N]> {
        if at < 0 || at.saturating_add(N as i64) > self.length {
            return Err(outside());
        }
        let from = self.start + at as usize;
        self.buffer.get(from..from + N).and_then(|b| b.try_into().ok()).ok_or_else(outside)
    }
    pub fn u8_at(&self, at: i64) -> Result<u8> {
        self.array::<1>(at).map(|b| b[0])
    }
    /// `getUint8(offset++)`.
    pub fn u8(&mut self) -> Result<u8> {
        self.read::<1>().map(|b| b[0])
    }
    /// The next `N` bytes.
    pub fn read<const N: usize>(&mut self) -> Result<[u8; N]> {
        let bytes = self.array(self.offset)?;
        self.offset += N as i64;
        Ok(bytes)
    }
    pub fn u32(&mut self) -> Result<u32> {
        self.read().map(u32::from_le_bytes)
    }
    /// `new Uint8Array(view.buffer, view.byteOffset + offset, length)`, and past it.
    pub fn bytes(&mut self, length: i64) -> Result<Bytes> {
        let slice = self.slice(length, length)?;
        self.offset += length;
        Ok(slice)
    }
    /// `bytes`, as a view.
    pub fn view(&mut self, length: i64) -> Result<View> {
        let start = self.start as i64 + self.offset;
        let length = self.bytes(length)?.len();
        Ok(View { buffer: self.buffer.clone(), start: start as usize, length })
    }
    /// The next `size` bytes, without moving; `length` is what the error counts them in.
    pub fn slice(&self, size: i64, length: i64) -> Result<Bytes> {
        let from = self.start as i64 + self.offset;
        if size < 0 || from < 0 || from.saturating_add(size) > self.buffer.len() as i64 {
            return Err(bad_length(length));
        }
        Ok(self.buffer.slice(from as usize..(from + size) as usize))
    }
    /// The bytes of `count` little-endian values of `width` bytes, and past them.
    pub fn values(&mut self, count: i64, width: i64) -> Result<Bytes> {
        // Unaligned, JS copies the bytes first, and the error counts bytes.
        let unaligned = (self.start as i64 + self.offset) % width != 0;
        if unaligned && count < 0 {
            return Err(Error::range_error("Invalid array buffer length"));
        }
        let bytes = self.slice(count.saturating_mul(width), if unaligned { count.saturating_mul(width) } else { count })?;
        self.offset += count * width;
        Ok(bytes)
    }
}

/// `TextDecoder.decode`: a leading BOM is dropped, malformed bytes are U+FFFD.
pub(crate) fn decode(bytes: &[u8]) -> Rc<str> {
    String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).into()
}
/// What `TextDecoder.decode` throws for something that is not bytes.
pub(crate) fn not_bytes() -> Error {
    Error::type_error("The \"list\" argument must be an instance of SharedArrayBuffer, ArrayBuffer or ArrayBufferView.").with_code("ERR_INVALID_ARG_TYPE")
}

/// `ArrayBuffer.slice(start, end)`.
pub(crate) fn array_buffer_slice(buffer: &Bytes, start: u64, end: u64) -> Bytes {
    let end = end.min(buffer.len() as u64);
    buffer.slice(start.min(end) as usize..end as usize)
}
