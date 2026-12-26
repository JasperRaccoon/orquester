//! Port of apps/daemon/src/repo-identities/image-sniff.ts
use orq_api_5::api_pkg::RepoIconStoredType;

/// What a repo icon's bytes really are, judged from the bytes alone, never from a declared content type or a file name. `None` when
/// they are none of the stored icon types ([`RepoIconStoredType`]).
///
/// SVG is text, so it has no magic number: it counts when the document (after an optional BOM, XML declaration, comments and doctype)
/// opens with an `<svg` root element and closes it. That is a shape check, not sanitizing: an SVG is only ever shown through `<img>`,
/// where its scripts do not run.
pub fn sniff_repo_icon(bytes: &[u8]) -> Option<RepoIconStoredType> {
    todo!()
}
