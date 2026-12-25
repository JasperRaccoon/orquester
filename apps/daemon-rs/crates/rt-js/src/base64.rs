//! Base64 as `Buffer` reads and writes it.
use ::base64::Engine;
use ::base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use rt_core::{Error, Result};

/// `buffer.toString("base64")`.
pub fn encode(bytes: impl AsRef<[u8]>) -> String {
    STANDARD.encode(bytes)
}
/// `buffer.toString("base64url")`: no padding.
pub fn encode_url(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}
const SKIP: u8 = 64;
const fn table() -> [u8; 256] {
    let mut t = [SKIP; 256];
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut i = 0;
    while i < 64 {
        t[alphabet[i] as usize] = i as u8;
        i += 1;
    }
    t[b'-' as usize] = 62;
    t[b'_' as usize] = 63;
    t
}
static TABLE: [u8; 256] = table();

/// `Buffer.from(s, "base64")` and `Buffer.from(s, "base64url")`: never fails. Either alphabet, characters outside
/// it skipped, everything from the first `=` ignored, padding optional.
pub fn decode(s: impl AsRef<[u8]>) -> Vec<u8> {
    let s = s.as_ref();
    if let Ok(v) = STANDARD.decode(s) {
        return v;
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3 + 3);
    let (mut acc, mut bits) = (0u32, 0);
    for b in s {
        if *b == b'=' {
            break;
        }
        let v = TABLE[*b as usize];
        if v == SKIP {
            continue;
        }
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}
/// `btoa(binary)` of bytes (TS builds the binary string from bytes first).
pub fn btoa(bytes: impl AsRef<[u8]>) -> String {
    encode(bytes)
}
/// `atob(s)` as the bytes its characters stand for; `InvalidCharacterError` where it throws.
pub fn atob(s: &str) -> Result<Vec<u8>> {
    let mut t: Vec<u8> = s.bytes().filter(|b| !matches!(b, b' ' | b'\t' | b'\n' | 0x0C | b'\r')).collect();
    let bad = |m: &str| Err(Error::named("InvalidCharacterError", m).with_code("5"));
    let given = t.len();
    for _ in 0..2 {
        if t.last() == Some(&b'=') {
            t.pop();
        }
    }
    if t.iter().any(|b| TABLE[*b as usize] == SKIP || matches!(b, b'-' | b'_')) {
        return bad("Invalid character");
    }
    if t.len() % 4 == 1 {
        return bad("The string to be decoded is not correctly encoded.");
    }
    if t.len() < given && !given.is_multiple_of(4) {
        return bad("Invalid character");
    }
    Ok(decode(t))
}
