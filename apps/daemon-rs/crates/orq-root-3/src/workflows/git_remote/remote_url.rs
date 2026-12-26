//! Port of apps/daemon/src/workflows/git-remote/remote-url.ts
//!
//! Pure helpers over git remote URLs: the repo key one git-trigger poller is shared under, the display name a trigger card shows,
//! and the shape check every URL passes before it reaches `git ls-remote` / `git clone` (spec
//! 2026-09-28-automated-workflows-design.md §6.2, §5.10).

/// A remote URL split into its host (lowercased, no port, no userinfo) and its path segments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedRemote {
    pub host: String,
    /// Path segments with `.git` and any browse suffix removed, original case.
    pub segments: Vec<String>,
}

/// Hosts that are aliases of one forge's canonical host.
const HOST_ALIASES: &[(&str, &str)] = &[
    ("ssh.github.com", "github.com"),
    ("www.github.com", "github.com"),
    ("ssh.bitbucket.org", "bitbucket.org"),
    ("www.bitbucket.org", "bitbucket.org"),
    ("altssh.bitbucket.org", "bitbucket.org"),
];

/// Forges whose repo path is always exactly `owner/repo` (anything after is a browse suffix).
const TWO_SEGMENT_HOSTS: &[&str] = &["github.com", "bitbucket.org"];

/// Why `url` may not be handed to git, or `None` when it may. Accepted: `https://`, `http://`, `ssh://`, `git://` and the scp-like
/// `[user@]host:path`. Refused: anything starting with `-` (an option to git), whitespace/control characters, `file://`, local paths
/// and `ext::`-style transports (`ext::` runs a command).
pub fn remote_url_problem(url: &str) -> Option<String> {
    todo!("{}", url.len())
}

/// Split a remote URL (any supported form) into host + path segments; `None` when unparseable.
pub fn parse_remote_url(input: &str) -> Option<ParsedRemote> {
    todo!("{}", input.len())
}

/// The key one repository is known by, whatever URL form names it: `host/owner/repo` (DC: `host/PROJECT/repo`), lowercased: the
/// forges treat both host and path case-insensitively, and `ssh.bitbucket.org`/`bitbucket.org` are one host. Ports, userinfo,
/// `.git`, a trailing slash and browse suffixes never change it. `None` for a URL git would not be handed.
pub fn repo_key_of(url: &str) -> Option<String> {
    todo!("{}", url.len())
}

/// "owner/repo" as the trigger card shows it (original case; DC `PROJECT/repo`, a GitLab subgroup `group/sub/repo`). Falls back to
/// the trimmed input when it cannot be parsed.
pub fn repo_display_name(url: &str) -> String {
    todo!("{}", url.len())
}

/// The URL with its credentials removed, so a remote read off a checkout (or typed into a trigger) never carries a token into a
/// persisted payload, a broadcast or a prompt. For `http(s)://` and `git://` the WHOLE userinfo goes
/// (`https://ghp_xxx@github.com/…` → `https://github.com/…`): GitHub accepts a token as the username alone, so keeping "the user"
/// can keep the secret, and the account's own transport authenticates reads of the URL. For `ssh://` the user is the login (`git`)
/// and stays; only a password goes. Non-URL (scp-like) forms are returned unchanged.
pub fn strip_url_credentials(url: &str) -> String {
    todo!("{}", url.len())
}

/// Redacts URL userinfo inside free text (git's stderr, an error message): any `//user:secret@`, and for `http(s)://` / `git://` any
/// `//anything@` (a bare token as the user) → `//***@`.
pub fn redact_url_userinfo(text: &str) -> String {
    todo!("{}", text.len())
}
