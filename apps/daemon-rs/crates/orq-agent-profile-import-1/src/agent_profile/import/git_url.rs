//! Port of apps/daemon/src/agent-profile/import/git-url.ts
//!
//! Agent profile imports: which Git URLs may be cloned (spec §6), and what to clone for a browse URL.
//!
//! Accepted: `https://host/…`, `ssh://[user@]host/…`, the scp-like `user@host:owner/repo(.git)`, and the GitHub-style tree URL
//! `https://host/<owner>/<repo>/tree/<ref>/<sub/path>` or the GitLab-style `https://host/<group…>/<repo>/-/tree/<ref>/<sub/path>`
//! (clone `https://host/<…>/<repo>.git` at `<ref>`, scan only `<sub/path>`; a ref with a `/` in it cannot be told apart from the path,
//! so the ref is the first segment after `tree`).
//!
//! Refused: `file://` and local paths, anything starting with `-` (an option to git), whitespace and control characters, every other
//! scheme (`http://`, `git://`, `ext::`…), and any URL carrying credentials: a password, or for `https://` any user name (GitHub takes
//! a bare token as one). Credentials never reach git's argv. A query or fragment is ignored.

use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use rt::str16;
use rt::uri::{decode_uri_component, encode_uri_component};
use rt::url::Url;

/// What [`parse_git_import_url`] found.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct GitImportSource {
    /// What `git clone` is given: credential-free, no query or fragment.
    pub clone_url: String,
    /// A branch or tag from a tree URL.
    pub r#ref: Option<String>,
    /// The folder a tree URL names, `/`-joined, never `..`; the scan starts there.
    pub sub_path: Option<String>,
    /// The repository's name (last segment without `.git`): names a skill at the repo root.
    pub repo_name: String,
}

const MAX_URL_LENGTH: usize = 2048;
const MAX_REF_LENGTH: usize = 250;

const UNSUPPORTED: &str = "Only https://, ssh:// and git@host:owner/repo URLs can be imported.";

fn refuse(message: impl Into<String>) -> rt::Error {
    profile_errors::import_failed(message).into()
}

fn repo_name_of(segment: Option<&str>) -> String {
    let name = rt::re!(r"\.git$", "i").replace(segment.unwrap_or(""), "");
    if name.is_empty() { "repository".to_owned() } else { name }
}

fn check_ref(r#ref: &str) -> rt::Result<String> {
    if r#ref.is_empty()
        || str16::len(r#ref) > MAX_REF_LENGTH
        || !rt::re!(r"^[A-Za-z0-9._][A-Za-z0-9._/-]*$").test(r#ref)
        || r#ref.contains("..")
        || r#ref.ends_with('/')
    {
        return Err(refuse(format!("\"{ref}\" is not a branch or tag name that can be cloned.")));
    }
    Ok(r#ref.to_owned())
}

fn check_sub_path(segments: &[String]) -> rt::Result<Option<String>> {
    for segment in segments {
        if segment == "." || segment == ".." || segment.contains(['/', '\\', '\0']) {
            return Err(refuse("The URL's folder path is not a plain path inside the repository."));
        }
    }
    Ok(if segments.is_empty() { None } else { Some(segments.join("/")) })
}

/// `https://host/<repo segments>.git`, each segment re-encoded.
fn https_clone_url(host: &str, repo: &[String]) -> String {
    let path = repo.iter().map(|segment| encode_uri_component(segment)).collect::<Vec<_>>().join("/");
    let suffix = if rt::re!(r"\.git$", "i").test(&path) { "" } else { ".git" };
    format!("https://{host}/{path}{suffix}")
}

struct TreeParts<'a> {
    repo: &'a [String],
    r#ref: &'a str,
    sub: &'a [String],
}

/// A browse URL's repo, ref and folder; `None` when `segments` is not one.
fn tree_parts(segments: &[String]) -> Option<TreeParts<'_>> {
    let is_tree = |i: usize| segments.get(i).is_some_and(|segment| segment == "tree");
    if let Some(gitlab) = segments.iter().position(|segment| segment == "-")
        && gitlab >= 2
        && is_tree(gitlab + 1)
        && segments.len() > gitlab + 2
    {
        return Some(TreeParts { repo: &segments[..gitlab], r#ref: &segments[gitlab + 2], sub: &segments[gitlab + 3..] });
    }
    if segments.len() >= 4 && is_tree(2) {
        return Some(TreeParts { repo: &segments[..2], r#ref: &segments[3], sub: &segments[4..] });
    }
    None
}

/// What to clone for `input`; fails with 400 `IMPORT_FAILED` saying why a URL is refused.
pub fn parse_git_import_url(input: &str) -> rt::Result<GitImportSource> {
    let url = str16::trim(input);
    if url.is_empty() {
        return Err(refuse("Enter the Git URL to import from."));
    }
    if str16::len(url) > MAX_URL_LENGTH {
        return Err(refuse("The Git URL is too long."));
    }
    if url.starts_with('-') {
        return Err(refuse("The Git URL may not start with '-'."));
    }
    if rt::re!(r"[\s\u0000-\u001f\u007f]").test(url) {
        return Err(refuse("The Git URL may not contain spaces or control characters."));
    }
    if rt::re!(r"^file:", "i").test(url) {
        return Err(refuse("Local repositories (file://) cannot be imported."));
    }
    if url.starts_with(['/', '.', '~']) || rt::re!(r"^[A-Za-z]:[\\/]").test(url) {
        return Err(refuse("Local paths cannot be imported; use the repository's https:// or ssh:// URL."));
    }

    // `user@host:path`: no scheme, no password, a host without a slash.
    if let Some(scp) = rt::re!(r"^([A-Za-z0-9._-]+)@([A-Za-z0-9](?:[A-Za-z0-9.-]*[A-Za-z0-9])?):(?!\/\/)([^:]+)$").exec(url) {
        let path = scp.str(3);
        if path.starts_with('-') {
            return Err(refuse("The Git URL's path may not start with '-'."));
        }
        let last = path.split('/').filter(|segment| !segment.is_empty()).next_back();
        return Ok(GitImportSource { clone_url: url.to_owned(), repo_name: repo_name_of(last), ..GitImportSource::default() });
    }
    // `user:secret@…` without a scheme: refused for its credentials rather than as a scheme.
    if rt::re!(r"^[^/@:]+:[^/@]*@").test(url) && !rt::re!(r"^[a-z][a-z0-9+.-]*:\/\/", "i").test(url) {
        return Err(refuse("The Git URL may not contain credentials."));
    }

    let Ok(parsed) = Url::parse(url) else { return Err(refuse(UNSUPPORTED)) };
    let scheme = parsed.protocol().to_lowercase();
    if scheme != "https:" && scheme != "ssh:" {
        return Err(refuse(UNSUPPORTED));
    }
    if !parsed.password().is_empty() || (scheme == "https:" && !parsed.username().is_empty()) {
        return Err(refuse(
            "The Git URL may not contain credentials. Use an ssh:// URL or the host's own git credentials for a private repository.",
        ));
    }
    if parsed.hostname().is_empty() || parsed.host().starts_with('-') || parsed.username().starts_with('-') {
        return Err(refuse(UNSUPPORTED));
    }

    let segments = parsed.pathname().split('/').filter(|segment| !segment.is_empty()).map(decode_uri_component).collect::<rt::Result<Vec<_>>>();
    let Ok(segments) = segments else { return Err(refuse("The Git URL's path is not valid.")) };
    let Some(first) = segments.first() else { return Err(refuse("The Git URL names no repository.")) };
    if first.starts_with('-') {
        return Err(refuse("The Git URL's path may not start with '-'."));
    }

    if scheme == "https:"
        && let Some(tree) = tree_parts(&segments)
    {
        return Ok(GitImportSource {
            clone_url: https_clone_url(parsed.host(), tree.repo),
            r#ref: Some(check_ref(tree.r#ref)?),
            sub_path: check_sub_path(tree.sub)?,
            repo_name: repo_name_of(tree.repo.last().map(String::as_str)),
        });
    }
    let user = if parsed.username().is_empty() { String::new() } else { format!("{}@", parsed.username()) };
    Ok(GitImportSource {
        clone_url: format!("{scheme}//{user}{}{}", parsed.host(), parsed.pathname()),
        repo_name: repo_name_of(segments.last().map(String::as_str)),
        ..GitImportSource::default()
    })
}

#[cfg(test)]
#[path = "git_url_test.rs"]
mod git_url_test;
