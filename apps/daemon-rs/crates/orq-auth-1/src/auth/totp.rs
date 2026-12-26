//! Port of apps/daemon/src/auth/totp.ts
//!
//! RFC 6238 time-based one-time passwords on `rt::crypto` alone: HMAC-SHA1, 6 digits, 30-second steps, the current step ±1 accepted. Secrets are
//! 20 random bytes, carried as RFC 4648 base32 without padding (what authenticator apps take). No third-party code in the login check.
use rt::uri::encode_uri_component;
use rt::url::UrlSearchParams;
use rt::{Error, Result, crypto, re};

pub const TOTP_PERIOD_SECONDS: i64 = 30;
pub const TOTP_DIGITS: usize = 6;
/// Steps either side of the current one a code may come from (clock drift, a slow typist).
const TOTP_WINDOW: i64 = 1;
const SECRET_BYTES: usize = 20;

const BASE32_ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32, no padding.
pub fn base32_encode(bytes: &[u8]) -> String {
    let symbol = |value: u32| char::from(BASE32_ALPHABET.as_bytes()[(value & 31) as usize]);
    let mut out = String::new();
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            out.push(symbol(buffer >> (bits - 5)));
            bits -= 5;
        }
        buffer &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(symbol(buffer << (5 - bits)));
    }
    out
}

/// RFC 4648 base32 → bytes. Case, spaces and `=` padding are ignored; any other symbol fails (`Not base32`).
pub fn base32_decode(text: &str) -> Result<Vec<u8>> {
    let clean = re!(r"[\s=]", "g").replace(text, "").to_uppercase();
    let mut out = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0;
    for char in clean.chars() {
        let value = BASE32_ALPHABET.find(char).ok_or_else(|| Error::new("Not base32"))?;
        buffer = (buffer << 5) | value as u32;
        bits += 5;
        if bits >= 8 {
            out.push((buffer >> (bits - 8)) as u8);
            bits -= 8;
        }
        buffer &= (1 << bits) - 1;
    }
    Ok(out)
}

/// A new authenticator secret (20 random bytes), base32.
pub fn generate_totp_secret() -> String {
    base32_encode(&crypto::random_bytes(SECRET_BYTES))
}

/// The 30-second step `at_ms` falls in.
pub fn totp_step(at_ms: i64) -> i64 {
    at_ms.div_euclid(1000 * TOTP_PERIOD_SECONDS)
}

fn code_for_step(key: &[u8], step: i64) -> String {
    let mac = crypto::hmac_sha1(key).update(step.to_be_bytes()).digest();
    let offset = usize::from(mac[mac.len() - 1] & 0x0f);
    let word = mac[offset..offset + 4].iter().fold(0u32, |word, byte| (word << 8) | u32::from(*byte));
    let binary = (word & 0x7fff_ffff) % 10u32.pow(TOTP_DIGITS as u32);
    format!("{binary:0TOTP_DIGITS$}")
}

/// The step `code` is valid for at `at_ms` (current ±1), or `None`. Steps at or before `after_step` (TS's default: -1) are never accepted (a code
/// already used, replayed). Every candidate is computed and compared in constant time; the latest matching step wins. Fails when `secret` is not
/// base32.
pub fn match_totp(secret: &str, code: &str, at_ms: i64, after_step: i64) -> Result<Option<i64>> {
    if !re!(r"^\d{6}$").test(code) {
        return Ok(None);
    }
    let key = base32_decode(secret)?;
    let current = totp_step(at_ms);
    let mut matched = None;
    for step in current - TOTP_WINDOW..=current + TOTP_WINDOW {
        if step < 0 {
            continue;
        }
        let ok = crypto::timing_safe_equal(code_for_step(&key, step).as_bytes(), code.as_bytes())?;
        if ok && step > after_step {
            matched = Some(step);
        }
    }
    Ok(matched)
}

/// What [`otpauth_uri`] takes.
#[derive(Clone, Copy, Debug)]
pub struct OtpauthUriInput<'a> {
    pub secret: &'a str,
    pub username: &'a str,
    pub host: &'a str,
}

/// What the enrollment QR code encodes:
/// `otpauth://totp/Orquester:<username>@<host>?secret=…&issuer=Orquester&algorithm=SHA1&digits=6&period=30`. Without a username the account is just
/// the host.
pub fn otpauth_uri(input: OtpauthUriInput<'_>) -> String {
    let OtpauthUriInput { secret, username, host } = input;
    let account = if username.is_empty() { host.to_owned() } else { format!("{username}@{host}") };
    let label = format!("{}:{}", encode_uri_component("Orquester"), encode_uri_component(&account));
    let query = UrlSearchParams::from_pairs([
        ("secret", secret),
        ("issuer", "Orquester"),
        ("algorithm", "SHA1"),
        ("digits", &TOTP_DIGITS.to_string()),
        ("period", &TOTP_PERIOD_SECONDS.to_string()),
    ]);
    format!("otpauth://totp/{label}?{query}")
}

#[cfg(test)]
#[path = "totp_test.rs"]
mod totp_test;
