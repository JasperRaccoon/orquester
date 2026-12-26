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

/// The target path of an `/api/fs/*` request: `p` (base64url) when present (malformed: `None`), otherwise the plain `path`; "" is `None`.
pub fn fs_path_from_query(query: &Query) -> Option<String> {
    todo!()
}
