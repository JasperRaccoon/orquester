//! The static web build: which files of the previous release may still be served, and the embeddable chat's prefix.
#![allow(dead_code)] // until the bodies that call these land

/// The embeddable chat's files that keep their name across builds; every other file under `/embed/` is content-hashed.
pub(super) const EMBED_UNHASHED_FILES: [&str; 3] = ["manifest.json", "LICENSES.txt", "variables.json"];

/// Whether `rel` (a path inside a web build, `/`-separated) is a content-hashed build output: the app's `assets/` or the embed's files
/// other than its fixed-name ones. Such a file never changes under its name.
pub(super) fn is_hashed_web_asset(rel: &str) -> bool {
    let _ = rel;
    todo!()
}

/// Whether the fallback build may answer for `pathname`: it must name a hashed asset after resolving `..` and symlinks, inside the
/// fallback root. A missing file is refused here too.
pub(super) fn fallback_asset_allowed(fallback_root: &str, pathname: &str) -> bool {
    let _ = (fallback_root, pathname);
    todo!()
}

/// The fallback web build's real path; `None` when it is missing, not a directory, or the live build itself.
pub(super) fn web_fallback_root(live_root: &str, dir: &str) -> Option<String> {
    let _ = (live_root, dir);
    todo!()
}

/// Whether a request path is under the embeddable chat's reserved `/embed` prefix.
pub(super) fn is_embed_path(path: &str) -> bool {
    path == "/embed" || path.starts_with("/embed/")
}

/// A request path percent-decoded as the router sees it; `None` when it is not valid percent-encoding.
pub(super) fn safe_decode_path(path: &str) -> Option<String> {
    let _ = path;
    todo!()
}
