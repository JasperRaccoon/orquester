//! Port of apps/daemon/src/workflows/git-remote/remote-url.ts
//!
//! Pure helpers over git remote URLs: the repo key one git-trigger poller is shared under, the display name a trigger card shows,
//! and the shape check every URL passes before it reaches
//! `git ls-remote` / `git clone`.
use rt::str16;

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

/// Hosts that are no Bitbucket Server: there `scm`, `projects` and `repos` are ordinary names.
const NOT_BITBUCKET_SERVER: [&str; 3] = ["github.com", "bitbucket.org", "gitlab.com"];

/// Why `url` may not be handed to git, or `None` when it may. Accepted: `https://`, `http://`, `ssh://`, `git://` and the scp-like
/// `[user@]host:path`. Refused: anything starting with `-` (an option to git), whitespace/control characters, `file://`, local paths
/// and `ext::`-style transports (`ext::` runs a command).
pub fn remote_url_problem(url: &str) -> Option<String> {
    let refused = |why: &str| Some(why.to_owned());
    if url.is_empty() {
        return refused("The repository URL is empty.");
    }
    if str16::len(url) > 2048 {
        return refused("The repository URL is too long.");
    }
    if url.starts_with('-') {
        return refused("The repository URL may not start with '-'.");
    }
    // Any whitespace or control character: never legitimate in a remote URL.
    if rt::re!(r"[\s\u0000-\u001f\u007f]").test(url) {
        return refused("The repository URL may not contain whitespace or control characters.");
    }
    if rt::re!(r"^(https?|ssh|git):\/\/[^/]", "i").test(url) {
        return None;
    }
    // scp-like `[user@]host:path`: the host has no slash, the path does not start with `//` (that would be `scheme://`), and `::` is
    // a remote-helper transport.
    if rt::re!(r"^([^@/:]+@)?[A-Za-z0-9][A-Za-z0-9.-]*:(?!:)(?!\/\/)[^\s]+$").test(url) {
        return None;
    }
    refused("Only https://, ssh://, git:// and git@host:owner/repo URLs are supported.")
}

/// Split a remote URL (any supported form) into host + path segments; `None` when unparseable.
pub fn parse_remote_url(input: &str) -> Option<ParsedRemote> {
    let url = str16::trim(input);
    if remote_url_problem(url).is_some() {
        return None;
    }
    let (host, path) = if let Some(scheme) = rt::re!(r"^([a-z]+):\/\/([^/?#]+)([^?#]*)", "i").exec(url) {
        // Drop userinfo (`user[:pass]@`) and any port; hosts are case-insensitive.
        let authority = rt::re!(r"^.*@").replace(scheme.str(2), "");
        let host = rt::re!(r":\d*$").replace(&authority, "");
        (rt::re!(r"^\[|\]$", "g").replace(&host, ""), scheme.str(3))
    } else {
        let scp = rt::re!(r"^(?:[^@/:]+@)?([^:/]+):(.*)$").exec(url)?;
        (scp.str(1).to_owned(), scp.str(2))
    };
    let host = host.to_lowercase();
    let host = HOST_ALIASES.iter().find(|(alias, _)| *alias == host).map_or(host, |(_, canonical)| (*canonical).to_owned());
    let mut segments: Vec<String> = path.split('/').map(str16::trim).filter(|segment| !segment.is_empty()).map(str::to_owned).collect();
    if let Some(last) = segments.last_mut() {
        *last = without_git_suffix(last);
    }
    if !NOT_BITBUCKET_SERVER.contains(&host.as_str()) {
        segments = dc_segments(&segments).unwrap_or(segments);
    }
    if TWO_SEGMENT_HOSTS.contains(&host.as_str()) {
        segments = segments.iter().take(2).map(|segment| without_git_suffix(segment)).collect();
    }
    segments.retain(|segment| !segment.is_empty());
    if host.is_empty() || segments.len() < 2 {
        return None;
    }
    Some(ParsedRemote { host, segments })
}

fn without_git_suffix(segment: &str) -> String {
    rt::re!(r"\.git$", "i").replace(segment, "")
}

/// Bitbucket Server/DC paths carry a context path and a transport marker before the repo: `…/scm/KEY/slug`,
/// `…/projects/KEY/repos/slug[/browse…]` and `…/users/name/repos/slug` (the personal project `~name`). Reduce each to
/// `[KEY, slug]`; `None` when the path is none of them.
fn dc_segments(segments: &[String]) -> Option<Vec<String>> {
    if let Some(scm) = segments.iter().rposition(|segment| segment == "scm")
        && segments.len() == scm + 3
    {
        return Some(segments[scm + 1..].to_vec());
    }
    segments.windows(4).find_map(|window| {
        let [kind, owner, repos, slug] = window else { return None };
        if !matches!(kind.as_str(), "projects" | "users") || repos != "repos" {
            return None;
        }
        let owner = if kind == "users" { format!("~{owner}") } else { owner.clone() };
        Some(vec![owner, without_git_suffix(slug)])
    })
}

/// The key one repository is known by, whatever URL form names it: `host/owner/repo` (DC: `host/PROJECT/repo`), lowercased: the
/// forges treat both host and path case-insensitively, and `ssh.bitbucket.org`/`bitbucket.org` are one host. Ports, userinfo,
/// `.git`, a trailing slash and browse suffixes never change it. `None` for a URL git would not be handed.
pub fn repo_key_of(url: &str) -> Option<String> {
    let parsed = parse_remote_url(url)?;
    Some(format!("{}/{}", parsed.host, parsed.segments.join("/")).to_lowercase())
}

/// "owner/repo" as the trigger card shows it (original case; DC `PROJECT/repo`, a GitLab subgroup `group/sub/repo`). Falls back to
/// the trimmed input when it cannot be parsed.
pub fn repo_display_name(url: &str) -> String {
    parse_remote_url(url).map_or_else(|| str16::trim(url).to_owned(), |parsed| parsed.segments.join("/"))
}

/// The URL with its credentials removed, so a remote read off a checkout (or typed into a trigger) never carries a token into a
/// persisted payload, a broadcast or a prompt. For `http(s)://` and `git://` the WHOLE userinfo goes
/// (`https://ghp_xxx@github.com/…` → `https://github.com/…`): GitHub accepts a token as the username alone, so keeping "the user"
/// can keep the secret, and the account's own transport authenticates reads of the URL. For `ssh://` the user is the login (`git`)
/// and stays; only a password goes. Non-URL (scp-like) forms are returned unchanged.
pub fn strip_url_credentials(url: &str) -> String {
    rt::re!(r"^([a-z][a-z0-9+.-]*:\/\/)([^@/?#]*)@", "i").replace_with(url, |found| {
        let (scheme, userinfo) = (found.str(1), found.str(2));
        if !rt::re!(r"^ssh(\+git)?:\/\/$|^git\+ssh:\/\/$", "i").test(scheme) {
            return scheme.to_owned();
        }
        let user = userinfo.split(':').next().unwrap_or("");
        if user.is_empty() { scheme.to_owned() } else { format!("{scheme}{user}@") }
    })
}

/// Redacts URL userinfo inside free text (git's stderr, an error message): any `//user:secret@`, and for `http(s)://` / `git://` any
/// `//anything@` (a bare token as the user) → `//***@`.
pub fn redact_url_userinfo(text: &str) -> String {
    rt::re!(r"(\b[a-z][a-z0-9+.-]*:)?\/\/([^/@\s]*)@", "gi").replace_with(text, |found| {
        let token_scheme = found.get(1).is_some_and(|scheme| rt::re!(r"^(https?|git):$", "i").test(scheme));
        if found.str(2).contains(':') || token_scheme { format!("{}//***@", found.str(1)) } else { found.text().to_owned() }
    })
}

#[cfg(test)]
#[path = "remote_url_test.rs"]
mod remote_url_test;
