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

/// What to clone for `input`; fails with 400 `IMPORT_FAILED` saying why a URL is refused.
pub fn parse_git_import_url(input: &str) -> rt::Result<GitImportSource> {
    todo!()
}
