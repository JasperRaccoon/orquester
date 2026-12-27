//! Port of apps/daemon/src/repo-identities/favicon.ts
//!
//! Fetching a website's favicon for a repo icon (spec 2026-10-18 §3b): the homepage over HTTPS, a tolerant `<link>` scan, then up to four
//! candidate fetches, every hop behind the SSRF guard in [`super::safe_fetch`], every image capped and sniffed like an upload.
use super::image_sniff::sniff_repo_icon;
use super::safe_fetch::{
    GuardedGetOptions, HostnameProblem, LookupAll, Overflow, SafeFetchError, SafeFetchErrorKind, UnsafeTestServer, check_request_url,
    guarded_get, hostname_problem,
};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{REPO_FAVICON_DOMAIN_MAX, REPO_ICON_MAX_BYTES, RepoIconStoredType, RepoIdentityErrorCode};
use rt::abort::AbortSignal;
use rt::buffer::TextDecoder;
use rt::net::{is_ipv4, is_ipv6};
use rt::str16::{self, is_whitespace, trim};
use rt::uri::decode_uri_component;
use rt::url::Url;
use rt::{Error, ErrorClass, Result, re};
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
    let trimmed = trim(input);
    let refuse = |why: &str| {
        let shown = if str16::len(trimmed) > 60 { format!("{}...", str16::slice(trimmed, 0, 57)) } else { trimmed.to_owned() };
        let message =
            if shown.is_empty() { "Enter a website domain, like example.com.".to_owned() } else { format!("Can't use \"{shown}\": {why}.") };
        Err(FaviconError::new(FaviconErrorCode::FaviconBadDomain, message).into())
    };
    if trimmed.is_empty() {
        return refuse("enter a website domain, like example.com");
    }
    if str16::len(trimmed) > REPO_FAVICON_DOMAIN_MAX {
        return refuse(&format!("a domain is at most {REPO_FAVICON_DOMAIN_MAX} characters"));
    }

    let scheme = re!(r"^([a-z][a-z0-9+.-]*):\/\/", "i").exec(trimmed);
    if scheme.as_ref().is_some_and(|scheme| !re!(r"^https?$", "i").test(scheme.str(1))) {
        return refuse("only http and https websites are supported");
    }
    let with_scheme = if scheme.is_some() { trimmed.to_owned() } else { format!("https://{trimmed}") };
    // The raw authority, before URL normalizes away a default port or an empty userinfo.
    let after = with_scheme.split_once("//").map_or("", |(_, after)| after);
    let authority = after.split(['/', '\\', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return refuse("a domain may not carry a username or password");
    }
    if authority.starts_with('[') {
        return refuse("IP addresses aren't supported, enter a domain name");
    }
    if authority.contains(':') {
        return refuse("a domain may not carry a port");
    }

    let Ok(url) = Url::parse(&with_scheme) else {
        return refuse("that isn't a website domain");
    };
    let hostname = url.hostname();
    // URL has already turned `0x7f.1`, `2130706433` and friends into dotted IPv4.
    let bare = hostname.strip_prefix('[').unwrap_or(hostname);
    if is_ipv4(hostname) || is_ipv6(bare.strip_suffix(']').unwrap_or(bare)) {
        return refuse("IP addresses aren't supported, enter a domain name");
    }
    let hostname = hostname.strip_suffix('.').unwrap_or(hostname);
    match hostname_problem(hostname) {
        Some(HostnameProblem::Local) => refuse("local and single-word names aren't supported, enter a public domain"),
        Some(HostnameProblem::Malformed) => refuse("that isn't a website domain"),
        None => Ok(hostname.to_owned()),
    }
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
    let host = normalize_favicon_domain(domain)?;
    let deadline = options.deadline.unwrap_or_else(|| AbortSignal::timeout(FAVICON_TIMEOUT_MS));
    let signal = match options.signal {
        Some(signal) => AbortSignal::any(&[deadline, signal]),
        None => deadline,
    };
    let get = |max_bytes: usize, overflow: Overflow, accept: &str| GuardedGetOptions {
        signal: signal.clone(),
        max_bytes,
        overflow,
        max_redirects: FAVICON_MAX_REDIRECTS,
        headers: IndexMap::from([("user-agent".to_owned(), USER_AGENT.to_owned()), ("accept".to_owned(), accept.to_owned())]),
        lookup: options.lookup.clone(),
        unsafe_test_server: options.unsafe_test_server,
    };
    let scheme = if options.unsafe_test_server.is_some() { "http:" } else { "https:" };

    let page = match guarded_get(&format!("{scheme}//{host}/"), &get(FAVICON_HTML_MAX_BYTES, Overflow::Truncate, HTML_ACCEPT)).await {
        Ok(page) => page,
        Err(error) => return Err(page_error(&host, &error).into()),
    };
    let page_ok = (200..=299).contains(&page.status);
    let html = if page_ok { TextDecoder::new().decode(&page.body)? } else { String::new() };
    let candidates = rank_icon_candidates(&scan_icon_links(&html, page.url.href()), page.url.href())?;

    let image = get(REPO_ICON_MAX_BYTES, Overflow::Reject, IMAGE_ACCEPT);
    let mut fetches = 0;
    let mut blocked = false;
    for candidate in candidates {
        if candidate.starts_with("data:") {
            if let Some(bytes) = decode_data_url(&candidate)
                && let Some(content_type) = sniff_repo_icon(&bytes)
            {
                return Ok(FetchedFavicon { domain: host, content_type, bytes });
            }
            continue;
        }
        if let Err(error) = check_request_url(&candidate, options.unsafe_test_server) {
            if kind_of(&error) == Some(SafeFetchErrorKind::Blocked) {
                blocked = true;
            }
            continue;
        }
        if fetches >= FAVICON_MAX_FETCHES {
            break;
        }
        fetches += 1;
        let response = match guarded_get(&candidate, &image).await {
            Ok(response) => response,
            Err(error) => {
                match kind_of(&error) {
                    Some(SafeFetchErrorKind::Aborted) => return Err(timed_out(&host).into()),
                    Some(SafeFetchErrorKind::Blocked) => blocked = true,
                    _ => {}
                }
                continue;
            }
        };
        if !(200..=299).contains(&response.status) {
            continue;
        }
        if let Some(content_type) = sniff_repo_icon(&response.body) {
            return Ok(FetchedFavicon { domain: host, content_type, bytes: response.body });
        }
    }

    if blocked {
        return Err(blocked_error(&host).into());
    }
    if !page_ok {
        let message = format!("Couldn't reach {host}: it answered HTTP {}.", page.status);
        return Err(FaviconError::new(FaviconErrorCode::FaviconUnreachable, message).into());
    }
    Err(FaviconError::new(FaviconErrorCode::FaviconNotFound, format!("No icon found on {host}.")).into())
}

fn kind_of(error: &Error) -> Option<SafeFetchErrorKind> {
    error.downcast_ref::<SafeFetchError>().map(|error| error.kind)
}

fn page_error(host: &str, error: &Error) -> FaviconError {
    let unreachable = |message: String| FaviconError::new(FaviconErrorCode::FaviconUnreachable, message);
    match kind_of(error) {
        Some(SafeFetchErrorKind::Blocked) => blocked_error(host),
        Some(SafeFetchErrorKind::Aborted) => timed_out(host),
        Some(SafeFetchErrorKind::TooManyRedirects) => unreachable(format!("Couldn't reach {host}: too many redirects.")),
        Some(SafeFetchErrorKind::InvalidUrl) => unreachable(format!("Couldn't reach {host} over HTTPS.")),
        Some(SafeFetchErrorKind::Network | SafeFetchErrorKind::TooLarge) | None => unreachable(format!("Couldn't reach {host}.")),
    }
}

fn blocked_error(host: &str) -> FaviconError {
    FaviconError::new(FaviconErrorCode::FaviconBlocked, format!("{host} points to a private or local address."))
}

fn timed_out(host: &str) -> FaviconError {
    FaviconError::new(FaviconErrorCode::FaviconUnreachable, format!("Couldn't reach {host}: it took too long to answer."))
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
    let text = re!(r"<!--[\s\S]*?(?:-->|$)", "g").replace(html, " ");
    let text = re!(r"<(script|style)\b[\s\S]*?(?:<\/\1\s*>|$)", "gi").replace(&text, " ");
    let mut base_url = page_url.to_owned();
    let base_href = tags_named(&text, "base").next().and_then(|tag| read_attributes(tag).shift_remove("href"));
    // A broken <base> is ignored.
    if let Some(href) = base_href.filter(|href| !href.is_empty())
        && let Ok(resolved) = Url::parse_with_base(trim(&decode_entities(&href)), page_url)
        && matches!(resolved.protocol(), "http:" | "https:")
    {
        base_url = resolved.href().to_owned();
    }

    let mut links = Vec::new();
    for source in tags_named(&text, "link") {
        let attributes = read_attributes(source);
        let attribute = |name: &str| attributes.get(name).map(String::as_str);
        let rel = attribute("rel").unwrap_or("").to_lowercase();
        let has = |token: &str| rel.split(is_whitespace).any(|part| part == token);
        if has("mask-icon") {
            continue;
        }
        let apple = has("apple-touch-icon") || has("apple-touch-icon-precomposed");
        if !apple && !has("icon") {
            continue;
        }
        let href = decode_entities(attribute("href").unwrap_or(""));
        let href = trim(&href);
        if href.is_empty() {
            continue;
        }
        let Ok(url) = Url::parse_with_base(href, &base_url) else {
            continue;
        };
        if !matches!(url.protocol(), "http:" | "https:" | "data:") {
            continue;
        }
        let r#type = attribute("type").map(|declared| trim(declared).to_lowercase()).filter(|declared| !declared.is_empty());
        if r#type.as_deref().is_some_and(|declared| !FETCHABLE_TYPES.contains(&declared)) {
            continue;
        }
        links.push(IconLink { url: url.href().to_owned(), apple, size: largest_size(attribute("sizes")), r#type });
    }
    links
}

/// The attribute source of each `<name ...>` tag (name matched case-insensitively, as a whole word), in document order. A single forward
/// pass instead of a regex: the `>` that closes a tag is found honoring quoted attribute values, and a tag that never closes ends the
/// scan: as in a browser, an unclosed tag (or quoted value) swallows the rest of the document. Linear in `text`.
fn tags_named<'t>(text: &'t str, name: &'static str) -> impl Iterator<Item = &'t str> {
    let mut from = 0;
    std::iter::from_fn(move || {
        loop {
            let open = from + text.get(from..)?.find('<')?;
            let Some(name_end) = name_end(text, open + 1, name).filter(|end| !text.as_bytes().get(*end).is_some_and(is_word_byte)) else {
                from = open + 1;
                continue;
            };
            let Some(close) = tag_end(text, name_end) else {
                from = text.len();
                return None;
            };
            from = close + 1;
            return Some(&text[name_end..close]);
        }
    })
}

/// Where `name` ends when the text at `from`, lowercased, starts with it (JS's lowercasing: the Kelvin sign is a `k`).
fn name_end(text: &str, from: usize, name: &str) -> Option<usize> {
    let mut chars = text[from..].chars();
    for expected in name.chars() {
        if !chars.next()?.to_lowercase().eq([expected]) {
            return None;
        }
    }
    Some(text.len() - chars.as_str().len())
}

/// The index of the `>` closing a tag whose attributes start at `from`.
fn tag_end(text: &str, from: usize) -> Option<usize> {
    let mut at = from;
    loop {
        at += text[at..].find(['>', '"', '\''])?;
        let found = text.as_bytes()[at];
        if found == b'>' {
            return Some(at);
        }
        at += 1;
        at += text[at..].find(char::from(found))? + 1;
    }
}

/// `[A-Za-z0-9_]`, what a regex `\b` treats as a word character.
fn is_word_byte(byte: &u8) -> bool {
    byte.is_ascii_alphanumeric() || *byte == b'_'
}

/// Candidate URLs to try, best first, de-duplicated: (1) an SVG `icon`; (2) any icon with a declared size of at least 64px (`any`
/// counts), largest first; (3) other apple-touch-icons; (4) other icons; (5) `/favicon.ico` at the page's origin. Fails only when
/// `page_url` is not a URL.
pub fn rank_icon_candidates(links: &[IconLink], page_url: &str) -> Result<Vec<String>> {
    let rank = |link: &IconLink| match link {
        _ if !link.apple && is_svg(link) => 1,
        IconLink { size: Some(size), .. } if *size >= 64.0 => 2,
        _ if link.apple => 3,
        _ => 4,
    };
    let mut ordered: Vec<(i32, &IconLink)> = links.iter().map(|link| (rank(link), link)).collect();
    // Stable: ties stay in document order.
    ordered.sort_by(|(a_rank, a), (b_rank, b)| {
        let larger_first = || {
            if *a_rank == 2 { b.size.unwrap_or(0.0).total_cmp(&a.size.unwrap_or(0.0)) } else { std::cmp::Ordering::Equal }
        };
        a_rank.cmp(b_rank).then_with(larger_first)
    });
    let mut urls: IndexSet<String> = ordered.into_iter().map(|(_, link)| link.url.clone()).collect();
    urls.insert(Url::parse_with_base("/favicon.ico", page_url)?.href().to_owned());
    Ok(urls.into_iter().collect())
}

fn is_svg(link: &IconLink) -> bool {
    if link.r#type.as_deref() == Some("image/svg+xml") {
        return true;
    }
    if link.url.starts_with("data:") {
        return re!(r"^data:image\/svg\+xml[;,]", "i").test(&link.url);
    }
    Url::parse(&link.url).is_ok_and(|url| url.pathname().to_lowercase().ends_with(".svg"))
}

fn largest_size(sizes: Option<&str>) -> Option<f64> {
    let mut largest: Option<f64> = None;
    for token in sizes?.to_lowercase().split(is_whitespace) {
        if token == "any" {
            return Some(f64::INFINITY);
        }
        if let Some(edges) = re!(r"^(\d+)x(\d+)$").exec(token) {
            let edge = |i| rt::num::number(edges.str(i));
            largest = Some(largest.unwrap_or(0.0).max(edge(1)).max(edge(2)));
        }
    }
    largest
}

/// A tag's attributes by lowercased name; the first of a repeated one counts.
fn read_attributes(source: &str) -> IndexMap<String, String> {
    let mut attributes = IndexMap::new();
    for found in re!(r#"([^\s"'<>/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+)))?"#, "g").match_all(source) {
        let value = found.get(2).or_else(|| found.get(3)).or_else(|| found.get(4)).unwrap_or("");
        attributes.entry(found.str(1).to_lowercase()).or_insert_with(|| value.to_owned());
    }
    attributes
}

fn decode_entities(value: &str) -> String {
    // UTF-16 units: a character written as two entities, one per half of its pair, is one character here too.
    let mut units: Vec<u16> = Vec::new();
    let mut rest = 0;
    for entity in re!(r"&(#x[0-9a-f]+|#\d+|[a-z]+);", "gi").match_all(value) {
        units.extend(value[rest..entity.start()].encode_utf16());
        rest = entity.end();
        let body = entity.str(1);
        let Some(number) = body.strip_prefix('#') else {
            let named = match body.to_ascii_lowercase().as_str() {
                "amp" => "&",
                "quot" => "\"",
                "apos" => "'",
                "lt" => "<",
                "gt" => ">",
                "nbsp" => " ",
                // TS looks the name up in a plain object, which inherits this one.
                "constructor" => "function Object() { [native code] }",
                _ => entity.text(),
            };
            units.extend(named.encode_utf16());
            continue;
        };
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => rt::num::parse_int(hex, 16),
            None => rt::num::parse_int(number, 10),
        };
        if !(code > 0.0 && code <= f64::from(0x10_ffff)) {
            units.extend(entity.text().encode_utf16());
        } else if let Some(character) = char::from_u32(code as u32) {
            units.extend_from_slice(character.encode_utf16(&mut [0; 2]));
        } else {
            units.push(code as u16);
        }
    }
    units.extend(value[rest..].encode_utf16());
    str16::from_units(&units)
}

// data: URLs

/// The bytes of a `data:` URL of a fetchable image type (base64 or percent-encoded), or `None` when it is another type, malformed, or
/// larger than `REPO_ICON_MAX_BYTES`.
pub fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    if !url.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:")) {
        return None;
    }
    let (declared, payload) = url[5..].split_once(',')?;
    let params: Vec<String> = declared.split(';').map(|part| trim(part).to_lowercase()).collect();
    if !params.first().is_some_and(|r#type| FETCHABLE_TYPES.contains(&r#type.as_str())) {
        return None;
    }
    if params.iter().any(|param| param == "base64") {
        let compact = decode_uri_component(payload).ok()?.replace(is_whitespace, "");
        if !re!(r"^[a-z0-9+/_-]*={0,2}$", "i").test(&compact) {
            return None;
        }
        if compact.len() * 3 / 4 > REPO_ICON_MAX_BYTES + 2 {
            return None;
        }
        // Reads both alphabets, as Node's `base64` and `base64url` do.
        let bytes = rt::base64::decode(&compact);
        return (bytes.len() <= REPO_ICON_MAX_BYTES).then_some(bytes);
    }
    let raw = payload.as_bytes();
    let hex = |at: usize| raw.get(at).and_then(|digit| char::from(*digit).to_digit(16)).map(|digit| digit as u8);
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        if bytes.len() >= REPO_ICON_MAX_BYTES {
            return None;
        }
        if raw[i] == b'%'
            && let (Some(high), Some(low)) = (hex(i + 1), hex(i + 2))
        {
            bytes.push(high << 4 | low);
            i += 3;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    Some(bytes)
}

#[cfg(test)]
#[path = "favicon_test.rs"]
mod favicon_test;
