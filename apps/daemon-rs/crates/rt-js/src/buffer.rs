//! `Buffer` text conversions, `StringDecoder`, `TextDecoder`. A `Buffer` is `Vec<u8>`, `&[u8]` or `bytes::Bytes`.
use rt_core::{Error, Result};

/// `buffer.toString("utf8")`, `Buffer.concat(..).toString()`: each malformed sequence is one U+FFFD; a BOM stays.
pub fn to_utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}
/// `to_utf8` of an owned buffer, without copying when it is valid.
pub fn into_utf8(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}
/// `buffer.toString("utf8", start, end)`: offsets past the end are clamped, `start >= end` is `""`.
pub fn to_utf8_range(bytes: &[u8], start: usize, end: usize) -> String {
    let end = end.min(bytes.len());
    to_utf8(bytes.get(start..end).unwrap_or_default())
}
/// `buffer.toString("latin1")` / `"binary"`.
pub fn to_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|b| *b as char).collect()
}
/// `Buffer.from(s, "latin1")` / `"binary"`: the low byte of each unit.
pub fn from_latin1(s: &str) -> Vec<u8> {
    s.encode_utf16().map(|u| u as u8).collect()
}
/// `buffer.toString("ascii")`: the high bit dropped.
pub fn to_ascii(bytes: &[u8]) -> String {
    bytes.iter().map(|b| (b & 0x7F) as char).collect()
}
/// `buffer.toString("utf16le")`; an odd last byte is ignored.
pub fn to_utf16le(bytes: &[u8]) -> String {
    String::from_utf16_lossy(&bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
}
/// `Buffer.from(s, "utf16le")`.
pub fn from_utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}
/// `buffer.toString("hex")`.
pub fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    bytes.iter().flat_map(|b| [HEX[(b >> 4) as usize] as char, HEX[(b & 15) as usize] as char]).collect()
}
/// `Buffer.from(s, "hex")`: stops at the first pair that is not hex.
pub fn from_hex(s: &str) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16);
    s.as_bytes().chunks_exact(2).map_while(|p| Some((hex(p[0])? * 16 + hex(p[1])?) as u8)).collect()
}
/// `buffer.indexOf(needle, from)`; `None` is -1.
pub fn index_of(bytes: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    memchr::memmem::find(bytes.get(from..)?, needle).map(|i| i + from)
}
/// `buffer.lastIndexOf(needle)`.
pub fn last_index_of(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    memchr::memmem::rfind(bytes, needle)
}

/// How many trailing bytes start a character that more bytes could complete.
fn incomplete(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let b = bytes[bytes.len() - back];
        if b & 0xC0 == 0x80 {
            continue;
        }
        let need = match b {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return 0,
        };
        let ok = need > back && {
            // Only a prefix UTF-8 allows is worth waiting for.
            let tail = &bytes[bytes.len() - back..];
            matches!(std::str::from_utf8(tail), Err(e) if e.error_len().is_none())
        };
        return if ok { back } else { 0 };
    }
    0
}
/// `new StringDecoder("utf8")`, and a stream after `setEncoding("utf8")`: holds back a character split between chunks.
#[derive(Clone, Debug, Default)]
pub struct StringDecoder {
    held: Vec<u8>,
}
impl StringDecoder {
    pub fn new() -> Self {
        Self::default()
    }
    /// `decoder.write(chunk)`.
    pub fn write(&mut self, chunk: &[u8]) -> String {
        if self.held.is_empty() {
            let keep = chunk.len() - incomplete(chunk);
            self.held.extend_from_slice(&chunk[keep..]);
            return to_utf8(&chunk[..keep]);
        }
        let mut all = std::mem::take(&mut self.held);
        all.extend_from_slice(chunk);
        self.held = all.split_off(all.len() - incomplete(&all));
        into_utf8(all)
    }
    /// `decoder.end()`: what is held, as U+FFFD.
    pub fn end(&mut self) -> String {
        into_utf8(std::mem::take(&mut self.held))
    }
}

/// `new TextDecoder("utf-8", { fatal, ignoreBOM })`.
#[derive(Clone, Debug, Default)]
pub struct TextDecoder {
    pub fatal: bool,
    /// Keep a leading BOM (JS's name, JS's sense).
    pub ignore_bom: bool,
    held: Vec<u8>,
    started: bool,
}
impl TextDecoder {
    pub fn new() -> Self {
        Self::default()
    }
    /// `new TextDecoder("utf-8", { fatal: true })`.
    pub fn fatal() -> Self {
        Self { fatal: true, ..Self::default() }
    }
    fn run(&mut self, bytes: &[u8], last: bool) -> Result<String> {
        let mut all = std::mem::take(&mut self.held);
        all.extend_from_slice(bytes);
        if !last {
            self.held = all.split_off(all.len() - incomplete(&all));
        }
        let mut text = match String::from_utf8(all) {
            Ok(s) => s,
            Err(_) if self.fatal => {
                self.held.clear();
                self.started = false;
                return Err(Error::type_error("The encoded data was not valid for encoding utf-8").with_code("ERR_ENCODING_INVALID_ENCODED_DATA"));
            }
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        };
        if !self.started && !text.is_empty() {
            self.started = true;
            if !self.ignore_bom && text.starts_with('\u{FEFF}') {
                text.drain(..3);
            }
        }
        self.started &= !last;
        Ok(text)
    }
    /// `decoder.decode(bytes)`: fails only when `fatal`; drops a leading BOM.
    pub fn decode(&mut self, bytes: &[u8]) -> Result<String> {
        self.run(bytes, true)
    }
    /// `decoder.decode(bytes, { stream: true })`; finish with `decode(&[])`.
    pub fn decode_stream(&mut self, bytes: &[u8]) -> Result<String> {
        self.run(bytes, false)
    }
}
