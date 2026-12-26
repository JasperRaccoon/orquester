//! Port of apps/daemon/src/auth/totp.ts
//!
//! RFC 6238 time-based one-time passwords on `rt::crypto` alone: HMAC-SHA1, 6 digits, 30-second steps, the current step ±1 accepted. Secrets are
//! 20 random bytes, carried as RFC 4648 base32 without padding (what authenticator apps take). No third-party code in the login check.
use rt::Result;

pub const TOTP_PERIOD_SECONDS: i64 = 30;
pub const TOTP_DIGITS: usize = 6;
/// Steps either side of the current one a code may come from (clock drift, a slow typist).
const TOTP_WINDOW: i64 = 1;
const SECRET_BYTES: usize = 20;

const BASE32_ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32, no padding.
pub fn base32_encode(bytes: &[u8]) -> String {
    todo!()
}

/// RFC 4648 base32 → bytes. Case, spaces and `=` padding are ignored; any other symbol fails (`Not base32`).
pub fn base32_decode(text: &str) -> Result<Vec<u8>> {
    todo!()
}

/// A new authenticator secret (20 random bytes), base32.
pub fn generate_totp_secret() -> String {
    todo!()
}

/// The 30-second step `at_ms` falls in.
pub fn totp_step(at_ms: i64) -> i64 {
    at_ms.div_euclid(1000 * TOTP_PERIOD_SECONDS)
}

/// The step `code` is valid for at `at_ms` (current ±1), or `None`. Steps at or before `after_step` (TS's default: -1) are never accepted (a code
/// already used, replayed). Every candidate is computed and compared in constant time; the latest matching step wins. Fails when `secret` is not
/// base32.
pub fn match_totp(secret: &str, code: &str, at_ms: i64, after_step: i64) -> Result<Option<i64>> {
    todo!()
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
    todo!()
}
