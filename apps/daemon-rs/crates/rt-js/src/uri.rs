//! `encodeURIComponent` and its relatives.
use rt_core::{Error, Result};

const HEX: &[u8; 16] = b"0123456789ABCDEF";
fn percent(out: &mut String, b: u8) {
    out.push('%');
    out.push(HEX[(b >> 4) as usize] as char);
    out.push(HEX[(b & 15) as usize] as char);
}
fn encode(s: &str, keep: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || keep.as_bytes().contains(&b) { out.push(b as char) } else { percent(&mut out, b) }
    }
    out
}
/// `encodeURIComponent(s)`.
pub fn encode_uri_component(s: &str) -> String {
    encode(s, "-_.!~*'()")
}
/// `encodeURI(s)`.
pub fn encode_uri(s: &str) -> String {
    encode(s, "-_.!~*'();/?:@&=+$,#")
}
fn decode(s: &str, reserved: &str) -> Result<String> {
    let malformed = || Error::named("URIError", "URI malformed");
    if !s.contains('%') {
        return Ok(s.to_owned());
    }
    let b = s.as_bytes();
    let byte = |i: usize| -> Option<u8> {
        let hex = |i: usize| b.get(i).and_then(|c| (*c as char).to_digit(16));
        if b.get(i) != Some(&b'%') { None } else { Some((hex(i + 1)? * 16 + hex(i + 2)?) as u8) }
    };
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            let next = s[i..].find('%').map_or(b.len(), |n| i + n);
            out.push_str(&s[i..next]);
            i = next;
            continue;
        }
        let first = byte(i).ok_or_else(malformed)?;
        let n = match first {
            0..=0x7F => 1,
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return Err(malformed()),
        };
        let mut char = [first, 0, 0, 0];
        for k in 1..n {
            char[k] = byte(i + k * 3).ok_or_else(malformed)?;
        }
        let text = std::str::from_utf8(&char[..n]).map_err(|_| malformed())?;
        if reserved.contains(text) { out.push_str(&s[i..i + 3]) } else { out.push_str(text) }
        i += n * 3;
    }
    Ok(out)
}
/// `decodeURIComponent(s)`; `URIError: URI malformed` on a broken escape or bytes that are not UTF-8.
pub fn decode_uri_component(s: &str) -> Result<String> {
    decode(s, "")
}
/// `decodeURI(s)`: escapes of `;/?:@&=+$,#` stay.
pub fn decode_uri(s: &str) -> Result<String> {
    decode(s, ";/?:@&=+$,#")
}
/// The global `escape(s)`: Latin-1 as `%XX`, other units as `%uXXXX`.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for u in s.encode_utf16() {
        match u8::try_from(u) {
            Ok(b) if b.is_ascii_alphanumeric() || b"@*_+-./".contains(&b) => out.push(b as char),
            Ok(b) => percent(&mut out, b),
            Err(_) => out.push_str(&format!("%u{u:04X}")),
        }
    }
    out
}
/// The global `unescape(s)`.
pub fn unescape(s: &str) -> String {
    let u: Vec<u16> = s.encode_utf16().collect();
    let hex = |from: usize, n: usize| -> Option<u16> {
        (0..n).try_fold(0u16, |v, k| Some(v << 4 | char::from_u32(*u.get(from + k)? as u32)?.to_digit(16)? as u16))
    };
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    while i < u.len() {
        if u[i] == b'%' as u16 {
            if u.get(i + 1) == Some(&(b'u' as u16)) {
                if let Some(v) = hex(i + 2, 4) {
                    out.push(v);
                    i += 6;
                    continue;
                }
            } else if let Some(v) = hex(i + 1, 2) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(u[i]);
        i += 1;
    }
    String::from_utf16_lossy(&out)
}
