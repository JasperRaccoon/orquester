//! The static web build: which files of the previous release may still be served, and the embeddable chat's prefix.
#![allow(dead_code)] // until the bodies that call these land
use rt::fs::sync;
use rt::{path, re, uri};

/// The embeddable chat's files that keep their name across builds; every other file under `/embed/` is content-hashed.
pub(super) const EMBED_UNHASHED_FILES: [&str; 3] = ["manifest.json", "LICENSES.txt", "variables.json"];

/// Whether `rel` (a path inside a web build, `/`-separated) is a content-hashed build output: the app's `assets/` or the embed's files
/// other than its fixed-name ones. Such a file never changes under its name.
pub(super) fn is_hashed_web_asset(rel: &str) -> bool {
    // A Vite output name with its content hash: `index-B3x_k9aZ.js` (the app), `katex.5e6f7a8b.js` (the embed).
    let hashed = re!(r"[.-][A-Za-z0-9_-]{8,}\.[A-Za-z0-9]+$");
    let parts: Vec<&str> = rel.split('/').collect();
    let name = parts.last().copied().unwrap_or("");
    if parts.len() < 2 || !hashed.test(name) {
        return false;
    }
    parts[0] == "assets" || (parts[0] == "embed" && !(parts.len() == 2 && EMBED_UNHASHED_FILES.contains(&name)))
}

/// Whether the fallback build may answer for `pathname`: it must name a hashed asset after resolving `..` and symlinks, inside the
/// fallback root. A missing file is refused here too.
pub(super) fn fallback_asset_allowed(fallback_root: &str, pathname: &str) -> bool {
    let Ok(real) = sync::realpath(&path::join(&[fallback_root, pathname])) else { return false };
    let rel = path::relative(fallback_root, &real);
    if rel.is_empty() || rel.starts_with("..") || rel.starts_with('/') || !sync::stat(&real).is_ok_and(|stats| stats.is_file()) {
        return false;
    }
    is_hashed_web_asset(&rel)
}

/// The fallback web build's real path; `None` when it is missing, not a directory, or the live build itself.
pub(super) fn web_fallback_root(live_root: &str, dir: &str) -> Option<String> {
    let real = sync::realpath(dir).ok()?;
    if !sync::stat(&real).ok()?.is_directory() || real == sync::realpath(live_root).ok()? {
        return None;
    }
    Some(real)
}

/// Whether a request path is under the embeddable chat's reserved `/embed` prefix.
pub(super) fn is_embed_path(path: &str) -> bool {
    path == "/embed" || path.starts_with("/embed/")
}

/// A request path percent-decoded as the router sees it; `None` when it is not valid percent-encoding.
pub(super) fn safe_decode_path(path: &str) -> Option<String> {
    uri::decode_uri_component(path).ok()
}
