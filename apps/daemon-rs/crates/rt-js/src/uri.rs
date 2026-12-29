//! `encodeURIComponent` and its relatives.
use rt_core::{Error, Result};

const HEX: &[u8; 16] = b"0123456789ABCDEF";
fn percent(out: &mut String, b: u8) {
    out.push('%');
    out.push(HEX[(b >> 4) as usize] as char);
    out.push(HEX[(b & 15) as usize] as char);
}
/// `encodeURIComponent(s)`.
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { out.push(b as char) } else { percent(&mut out, b) }
    }
    out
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
