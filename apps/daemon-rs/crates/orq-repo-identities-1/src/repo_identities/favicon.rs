//! Port of apps/daemon/src/repo-identities/favicon.ts
//!
//! Fetching a website's favicon for a repo icon (spec 2026-10-18 §3b): the homepage over HTTPS, a tolerant `<link>` scan, then up to four
//! candidate fetches, every hop behind the SSRF guard in [`super::safe_fetch`], every image capped and sniffed like an upload.
use super::safe_fetch::{LookupAll, UnsafeTestServer};
use orq_api_5::api_pkg::{RepoIconStoredType, RepoIdentityErrorCode};
use rt::abort::AbortSignal;
use rt::{ErrorClass, Result};
use std::borrow::Cow;

rt::string_enum! {
    /// [`FaviconError::code`].
    pub enum FaviconErrorCode {
        FaviconBadDomain = "FAVICON_BAD_DOMAIN",
        FaviconBlocked = "FAVICON_BLOCKED",
        FaviconUnreachable = "FAVICON_UNREACHABLE",
        FaviconNotFound = "FAVICON_NOT_FOUND",
    }
}
impl From<FaviconErrorCode> for RepoIdentityErrorCode {
    fn from(code: FaviconErrorCode) -> Self {
        match code {
            FaviconErrorCode::FaviconBadDomain => Self::FaviconBadDomain,
            FaviconErrorCode::FaviconBlocked => Self::FaviconBlocked,
            FaviconErrorCode::FaviconUnreachable => Self::FaviconUnreachable,
            FaviconErrorCode::FaviconNotFound => Self::FaviconNotFound,
        }
    }
}

/// A refusal whose `message` is user-facing: it names the domain and never carries a response body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaviconError {
    pub code: FaviconErrorCode,
    pub message: String,
}
impl FaviconError {
    pub fn new(code: FaviconErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
impl ErrorClass for FaviconError {
    fn name(&self) -> Cow<'static, str> {
        "FaviconError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
}

/// What [`fetch_favicon`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedFavicon {
    /// The normalized hostname, e.g. `matssmile.com`.
    pub domain: String,
    /// Sniffed, never declared.
    pub content_type: RepoIconStoredType,
    /// At most `REPO_ICON_MAX_BYTES`.
    pub bytes: Vec<u8>,
}

/// The whole operation: homepage, redirects and every candidate.
pub const FAVICON_TIMEOUT_MS: i64 = 8_000;
pub const FAVICON_HTML_MAX_BYTES: usize = 1024 * 1024;
pub const FAVICON_MAX_REDIRECTS: i64 = 3;
pub const FAVICON_MAX_FETCHES: i64 = 4;
const USER_AGENT: &str = "Orquester-favicon/1 (+https://github.com/JasperRaccoon/orquester)";
const HTML_ACCEPT: &str = "text/html,application/xhtml+xml;q=0.9,*/*;q=0.5";
const IMAGE_ACCEPT: &str = "image/svg+xml,image/png,image/webp,image/jpeg,image/x-icon,image/*;q=0.8,*/*;q=0.5";

/// `matssmile.com` / `https://www.matssmile.com/x` → its hostname (punycode, lowercased, no trailing dot). Fails with
/// `FAVICON_BAD_DOMAIN` for IP literals, ports, credentials, `localhost`, `.local`/`.internal` names, metadata hosts, single-label names,
/// non-http(s) schemes and anything over 253 chars. (TS reads a non-string as `""`: pass that.)
pub fn normalize_favicon_domain(input: &str) -> Result<String> {
    todo!()
}

/// [`fetch_favicon`]'s options.
#[derive(Clone, Default)]
pub struct FetchFaviconOptions {
    /// Aborts the fetch (reported as `FAVICON_UNREACHABLE`).
    pub signal: Option<AbortSignal>,
    /// DNS resolution; [`super::safe_fetch::default_lookup_all`] when `None`.
    pub lookup: Option<LookupAll>,
    /// Replaces the built-in [`FAVICON_TIMEOUT_MS`] deadline (tests drive it by hand).
    pub deadline: Option<AbortSignal>,
    /// TEST ONLY, see [`super::safe_fetch::GuardedGetOptions::unsafe_test_server`]. The routes never pass it.
    pub unsafe_test_server: Option<UnsafeTestServer>,
}

/// Fetch `domain`'s best icon over HTTPS behind the SSRF guard. Every error is a [`FaviconError`].
pub async fn fetch_favicon(domain: &str, options: FetchFaviconOptions) -> Result<FetchedFavicon> {
    todo!()
}

// The <link> scan and candidate order (pure)

/// One icon `<link>` of a page.
#[derive(Clone, Debug, PartialEq)]
pub struct IconLink {
    /// Absolute: resolved against the page (or its `<base href>`).
    pub url: String,
    /// `apple-touch-icon` / `apple-touch-icon-precomposed`, rather than plain `icon`.
    pub apple: bool,
    /// Largest declared `sizes` edge in px; infinite for `any`; `None` when undeclared.
    pub size: Option<f64>,
    /// The declared `type`, lowercased; `None` when undeclared.
    pub r#type: Option<String>,
}

/// Declared types worth fetching; anything else declared (e.g. `image/gif`) is skipped.
const FETCHABLE_TYPES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/webp",
    "image/svg+xml",
    "image/x-icon",
    "image/vnd.microsoft.icon",
    "image/ico",
    "image/icon",
];

/// The icon `<link>`s of an HTML document, in document order: `rel` holding the token `icon`, `apple-touch-icon` or
/// `apple-touch-icon-precomposed` (never `mask-icon`), with an `href` that resolves against `page_url` to http(s) or a `data:` URL. A
/// tolerant scan, not a parser: comments, scripts and styles are skipped; unquoted and single-quoted attributes are read. Linear in
/// `html`.
pub fn scan_icon_links(html: &str, page_url: &str) -> Vec<IconLink> {
    todo!()
}

/// Candidate URLs to try, best first, de-duplicated: (1) an SVG `icon`; (2) any icon with a declared size of at least 64px (`any`
/// counts), largest first; (3) other apple-touch-icons; (4) other icons; (5) `/favicon.ico` at the page's origin. Fails only when
/// `page_url` is not a URL.
pub fn rank_icon_candidates(links: &[IconLink], page_url: &str) -> Result<Vec<String>> {
    todo!()
}

// data: URLs

/// The bytes of a `data:` URL of a fetchable image type (base64 or percent-encoded), or `None` when it is another type, malformed, or
/// larger than `REPO_ICON_MAX_BYTES`.
pub fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    todo!()
}
