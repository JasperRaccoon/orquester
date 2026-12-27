//! Port of apps/daemon/src/knowledge/store/normalize.ts
use rt::url::{Url, UrlSearchParams};
use rt::{crypto, intl, re, sort, str16};
use std::collections::HashSet;
use std::sync::LazyLock;

/// The body as hashed for dedup and the embedding cache: NFC, trimmed, every whitespace run collapsed to one space. The stored body stays
/// verbatim.
pub fn normalize_knowledge_body(body: &str) -> String {
    let body = str16::nfc(body);
    re!(r"\s+", "g").replace(str16::trim(&body), " ")
}

/// sha256 hex of [`normalize_knowledge_body`].
pub fn knowledge_content_hash(body: &str) -> String {
    crypto::sha256_hex(normalize_knowledge_body(body))
}

// URLs

const TRACKING_PARAMS: &[&str] = &[
    "fbclid", "gclid", "dclid", "gbraid", "wbraid", "msclkid", "mc_cid", "mc_eid", "igshid", "ref", "ref_src", "ref_url", "si", "_hsenc", "_hsmi", "mkt_tok",
];
/// X's share links append `?s=20&t=…`; on x.com they never change what is shown.
const X_SHARE_PARAMS: &[&str] = &["s", "t", "src", "lang"];
const X_HOSTS: &[&str] = &["x.com", "twitter.com", "mobile.twitter.com", "mobile.x.com", "fxtwitter.com", "vxtwitter.com", "fixupx.com"];

/// The URL as compared for dedup: https, lowercase host without `www.`, `twitter.com` ≡ `x.com` (and an X post's path reduced to its status
/// id), tracking parameters and the fragment dropped, the remaining parameters sorted, no trailing slash. `None` when it is not an http(s)
/// URL.
pub fn normalize_knowledge_url(raw: &str) -> Option<String> {
    let url = Url::parse(str16::trim(raw)).ok()?;
    if url.protocol() != "http:" && url.protocol() != "https:" {
        return None;
    }
    let host = url.hostname().to_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);
    let host = host.strip_prefix("www.").unwrap_or(host);
    let is_x = X_HOSTS.contains(&host);
    let host = if is_x { "x.com" } else { host };
    let mut path = re!(r"\/{2,}", "g").replace(url.pathname(), "/");
    if is_x {
        path = match re!(r"^\/(?:[^/]+|i\/web|i)\/status(?:es)?\/(\d+)", "i").exec(&path) {
            Some(status) => format!("/i/status/{}", status.str(1)),
            None => path.to_lowercase(),
        };
    }
    let path = path.trim_end_matches('/');
    let mut params: Vec<(String, String)> = url
        .search_params()
        .iter()
        .filter(|(key, _)| {
            let lower = key.to_lowercase();
            !(lower.starts_with("utm_") || TRACKING_PARAMS.contains(&lower.as_str()) || (is_x && X_SHARE_PARAMS.contains(&lower.as_str())))
        })
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    sort::sort_by(&mut params, |(a, av), (b, bv)| if a == b { intl::locale_compare(av, bv) } else { intl::locale_compare(a, b) });
    let query = if params.is_empty() { String::new() } else { format!("?{}", UrlSearchParams::from_pairs(params)) };
    let port = match url.port() {
        "" | "80" | "443" => String::new(),
        port => format!(":{port}"),
    };
    Some(format!("https://{host}{port}{path}{query}"))
}

// Near-duplicate text

/// Near-identical: shingle Jaccard at least this (and so lengths within the same ratio).
pub const NEAR_DUPLICATE_JACCARD: f64 = 0.9;
/// MinHash pre-filter: candidates whose estimate reaches this get an exact comparison.
const MINHASH_CANDIDATE: f64 = 0.75;
const MINHASH_SIZE: usize = 64;
const SHINGLE: usize = 3;

/// FNV-1a over UTF-16 units.
fn fnv1a(text: &str) -> u32 {
    text.encode_utf16().fold(0x811c_9dc5, |hash, unit| (hash ^ u32::from(unit)).wrapping_mul(0x0100_0193))
}

/// murmur3's finalizer: a cheap, well-mixed 32-bit permutation.
fn mix(value: u32) -> u32 {
    let mut h = value;
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

static SEEDS: LazyLock<[u32; MINHASH_SIZE]> = LazyLock::new(|| std::array::from_fn(|i| mix(0x9e37_79b9_u32.wrapping_mul(i as u32 + 1))));

fn words(body: &str) -> Vec<String> {
    let text = str16::nfkc(&normalize_knowledge_body(body)).to_lowercase();
    re!(r"[\p{L}\p{N}]+", "gu").match_strs(&text).into_iter().map(str::to_owned).collect()
}

/// The body's word 3-shingles, hashed (the words themselves for a body under three words).
pub fn knowledge_shingles(body: &str) -> HashSet<u32> {
    let tokens = words(body);
    if tokens.len() < SHINGLE {
        return tokens.iter().map(|token| fnv1a(token)).collect();
    }
    tokens.windows(SHINGLE).map(|shingle| fnv1a(&shingle.join(" "))).collect()
}

/// Shared over all; 1 for two empty sets.
pub fn jaccard(a: &HashSet<u32>, b: &HashSet<u32>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let shared = small.iter().filter(|value| large.contains(value)).count();
    shared as f64 / (a.len() + b.len() - shared) as f64
}

/// A compact, deterministic fingerprint of a body kept in memory for every entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeTextSignature {
    pub shingle_count: usize,
    pub minhash: Box<[u32; MINHASH_SIZE]>,
}

/// The signature of a body's [`knowledge_shingles`].
pub fn knowledge_text_signature(shingles: &HashSet<u32>) -> KnowledgeTextSignature {
    let mut minhash = Box::new([u32::MAX; MINHASH_SIZE]);
    for shingle in shingles {
        for (least, seed) in minhash.iter_mut().zip(SEEDS.iter()) {
            *least = (*least).min(mix(shingle ^ seed));
        }
    }
    KnowledgeTextSignature { shingle_count: shingles.len(), minhash }
}

/// Whether two signatures may be near-identical: similar sizes (Jaccard ≥ t implies a size ratio ≥ t) and a MinHash estimate high enough to
/// be worth the exact comparison.
pub fn may_be_near_duplicate(a: &KnowledgeTextSignature, b: &KnowledgeTextSignature) -> bool {
    let small = a.shingle_count.min(b.shingle_count);
    let large = a.shingle_count.max(b.shingle_count);
    // No words at all (emoji, symbols): nothing to compare, so only an exact hash match is a duplicate.
    if small == 0 {
        return false;
    }
    if (small as f64) / (large as f64) < NEAR_DUPLICATE_JACCARD {
        return false;
    }
    let same = a.minhash.iter().zip(b.minhash.iter()).filter(|(x, y)| x == y).count();
    same as f64 / MINHASH_SIZE as f64 >= MINHASH_CANDIDATE
}
