//! Port of apps/daemon/src/fs-path-query.ts
//!
//! The `/api/fs/*` GET routes take their target path from the query string in one of two spellings:
//!
//! - `?path=<url-encoded path>`: the plain form (curl, scripts, older bundles)
//! - `?p=<base64url(path)>`: what the shipped clients send
//!
//! The encoded form exists because browser ad blockers filter on the raw request URL, query included: a file under `banners/` or named
//! `*_300x250.jpg` dies in the browser before it reaches the daemon. It is NOT a security measure, and the decoded path goes through
//! exactly the same sandbox check.
//!
//! Encoding is strict: a malformed `p` decodes to `None` (never to a partially decoded path, and never falling through to `path`: the
//! client chose one spelling, and silently reading the other would hide a broken encoder). Callers treat `None` as "path required" (400).
use fastify::Query;
use rt::base64;
use rt::buffer::TextDecoder;

/// Strict base64url to UTF-8 decode, or `None` for anything malformed.
fn decode_fs_path_param(value: &str) -> Option<String> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return None;
    }
    let bytes = base64::decode(value);
    // The decoder silently drops trailing bits; only accept an input that round-trips exactly, so a truncated or garbled value can't
    // resolve to a path.
    if base64::encode_url(&bytes) != value {
        return None;
    }
    TextDecoder::fatal().decode(&bytes).ok().filter(|path| !path.is_empty())
}

/// The target path of an `/api/fs/*` request: `p` (base64url) when present (malformed: `None`), otherwise the plain `path`; "" is `None`.
pub fn fs_path_from_query(query: &Query) -> Option<String> {
    if let Some(encoded) = query.value("p") {
        // Several `p` never are one base64url text.
        return encoded.as_str().and_then(decode_fs_path_param);
    }
    query.get("path").filter(|path| !path.is_empty()).map(str::to_owned)
}
