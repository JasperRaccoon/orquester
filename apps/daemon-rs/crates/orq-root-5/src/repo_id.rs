//! Port of apps/daemon/src/repo-id.ts
use orq_api_5::api_pkg::repo_display_name;
use orq_root_3::workflows::git_remote::remote_url::{repo_key_of, strip_url_credentials};
use rt::path::{is_absolute, join, resolve};
use rt::{Result, fs, re, str16};

/// What one read of a checkout's `.git`/config yields: its `repo_id` and the raw `origin` URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoInfo {
    /// The value behind `ProjectSummary.repoId` (see [`detect_repo_info`]).
    pub repo_id: String,
    /// The `url` of `[remote "origin"]` exactly as configured. It MAY carry credentials, so it never leaves the daemon as is
    /// ([`remote_repo_fields`] strips them). Present even when `repo_id` fell back to the checkout's path because the URL's authority is
    /// ambiguous.
    pub origin_url: Option<String>,
}

/// The `ProjectSummary` remote fields of [`remote_repo_fields`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRepoFields {
    pub repo_key: String,
    pub repo_name: String,
    pub clone_url: String,
}

/// Best-effort identity of the git repository a project directory belongs to: the value behind `ProjectSummary.repoId`, which clients use
/// to group projects that are checkouts of one repo (sibling clones, `git worktree` worktrees).
///
/// 1. the `origin` remote URL, normalized (sibling clones share it wherever they live; skipped when [`normalize_git_url`] finds the URL
///    ambiguous);
/// 2. the realpathed root of the main checkout (a linked worktree's `gitdir:` resolves through `<repo>/.git/worktrees/<name>`), or the bare
///    repository a worktree belongs to: local-only repos;
/// 3. `None`: not a git checkout, or unreadable; the project groups on its own.
///
/// Reads `.git`/`config` directly instead of spawning `git`: this runs for every project on every workspace listing.
pub async fn detect_repo_info(project_dir: &str) -> Option<RepoInfo> {
    let layout = resolve_git_layout(project_dir).await.ok().flatten()?;
    let config = fs::read_file_to_string(&join(&[&layout.git_dir, "config"])).await.ok();
    let origin_url = parse_origin_url(config.as_deref());
    if let Some(repo_id) = origin_url.as_deref().and_then(normalize_git_url) {
        return Some(RepoInfo { repo_id, origin_url });
    }
    // No origin, or one whose authority is ambiguous: identify the repo by where it lives.
    let repo_id = fs::realpath(&layout.root).await.unwrap_or(layout.root);
    Some(RepoInfo { repo_id, origin_url })
}

/// The `ProjectSummary` remote fields for an `origin` URL: `repo_key_of`, `repo_display_name` and `strip_url_credentials`. `None` (all
/// three omitted) when the URL is no parseable remote (a local path, `file://`), or when stripping cannot prove the result
/// credential-free (a malformed userinfo with an unencoded `@`, `/`, `?` or `#`), so a secret never reaches a response through any of them.
pub fn remote_repo_fields(origin_url: &str) -> Option<RemoteRepoFields> {
    let clone_url = strip_url_credentials(str16::trim(origin_url));
    if !userinfo_free(&clone_url) {
        return None;
    }
    let repo_key = repo_key_of(&clone_url)?;
    Some(RemoteRepoFields { repo_key, repo_name: repo_display_name(&clone_url), clone_url })
}

/// Whether a stripped URL is free of secrets: past `scheme://` no `@` may remain, except one `ssh://` login (`user@`, no `:password`)
/// inside the authority. Scp-like forms (`git@host:o/r`) pass: their user is an ssh login, and `remote_url_problem` refuses one
/// containing `:`.
fn userinfo_free(url: &str) -> bool {
    let Some(scheme) = re!(r"^([a-z][a-z0-9+.-]*):\/\/", "i").exec(url) else { return true };
    let rest = scheme.after();
    let Some((login, after)) = rest.split_once('@') else { return true };
    re!(r"^(ssh|ssh\+git|git\+ssh)$", "i").test(scheme.str(1)) && !after.contains('@') && !login.contains(['/', '?', '#', ':'])
}

struct GitLayout {
    root: String,
    git_dir: String,
}

/// Where the repo's config lives (`git_dir`) and what its main checkout is (`root`), for a plain checkout, a linked worktree, or any
/// other gitfile (e.g. a submodule, whose target dir carries its own config).
async fn resolve_git_layout(project_dir: &str) -> Result<Option<GitLayout>> {
    let git_path = join(&[project_dir, ".git"]);
    if fs::stat(&git_path).await?.is_directory() {
        return Ok(Some(GitLayout { root: project_dir.into(), git_dir: git_path }));
    }
    let gitfile = fs::read_file_to_string(&git_path).await?;
    let Some(found) = re!(r"^gitdir:\s*(.+?)\s*$", "m").exec(&gitfile) else { return Ok(None) };
    let target = found.str(1);
    let git_dir = if is_absolute(target) { target.to_owned() } else { resolve(&[project_dir, target]) };
    let parts: Vec<&str> = git_dir.split('/').collect();
    if let [root @ .., ".git", "worktrees", _] = parts.as_slice()
        && !root.is_empty()
    {
        let root = root.join("/");
        let root = if root.is_empty() { "/".to_owned() } else { root };
        return Ok(Some(GitLayout { git_dir: join(&[&root, ".git"]), root }));
    }
    // A worktree of a bare repository (`/srv/app.git`): git names the shared dir, where the config is, in `commondir`.
    let common_dir = fs::read_file_to_string(&join(&[&git_dir, "commondir"])).await.unwrap_or_default();
    let common_dir = str16::trim(&common_dir);
    if !common_dir.is_empty() {
        let shared = resolve(&[&git_dir, common_dir]);
        return Ok(Some(GitLayout { root: shared.clone(), git_dir: shared }));
    }
    Ok(Some(GitLayout { root: project_dir.into(), git_dir }))
}

/// The first `url` of `[remote "origin"]` in a git config, without spawning git. Values follow git's syntax: double quotes group (and
/// protect `#`/`;`), backslash escapes, an unquoted `#`/`;` starts a comment. `insteadOf` rewrites and `pushurl` are not applied.
pub fn parse_origin_url(config: Option<&str>) -> Option<String> {
    let mut in_origin = false;
    for raw_line in config?.split('\n') {
        let line = str16::trim(raw_line);
        if line.starts_with('[') {
            // Section names are case-insensitive; subsection names (the remote's name) are not.
            let header = re!(r#"^\[\s*([A-Za-z0-9.-]+)\s+"((?:[^"\\]|\\.)*)"\s*\]"#).exec(line);
            in_origin = header.is_some_and(|header| header.str(1).to_lowercase() == "remote" && header.str(2) == "origin");
        } else if in_origin {
            let raw = re!(r"^url\s*=(.*)$", "i").exec(line);
            let url = raw.map(|raw| parse_config_value(raw.str(1))).unwrap_or_default();
            if !url.is_empty() {
                return Some(url);
            }
        }
    }
    None
}

/// One git config value as git reads it: quotes, escapes, comments, outer whitespace.
fn parse_config_value(raw: &str) -> String {
    let (mut out, mut space, mut quoted) = (String::new(), String::new(), false);
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        let c = match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some('b') => '\u{8}',
                Some(escaped) => escaped,
                None => c,
            },
            '"' => {
                quoted = !quoted;
                continue;
            }
            '#' | ';' if !quoted => break,
            ' ' | '\t' if !quoted => {
                // Whitespace inside an unquoted value survives; leading and trailing whitespace does not.
                if !out.is_empty() {
                    space.push(c);
                }
                continue;
            }
            _ => c,
        };
        out.push_str(&std::mem::take(&mut space));
        out.push(c);
    }
    out
}

/// Collapse the URL forms git accepts for one repo onto a single key: protocol and `user@` are dropped, the host is lowercased, the
/// scp-like `host:path` colon becomes a slash, and a trailing `.git`/slash is stripped. The path keeps its case.
///
/// `None` for a `scheme://` URL whose authority is ambiguous (an `@` still left after the userinfo is dropped, e.g. a password holding an
/// unencoded `/`), since any key derived from it could carry part of a secret.
pub fn normalize_git_url(url: &str) -> Option<String> {
    let trimmed = str16::trim(url);
    let protocol = re!(r"^[a-z+]+:\/\/", "i").exec(trimmed);
    let mut rest = match &protocol {
        Some(protocol) => protocol.after().to_owned(),
        None => match re!(r"^(?:[^/@]+@)?([^/:]+):(.*)$").exec(trimmed) {
            Some(scp) => format!("{}/{}", scp.str(1), scp.str(2)),
            None => trimmed.to_owned(),
        },
    };
    // Through the LAST `@` before the path, so a password holding an unencoded `@` cannot survive.
    rest = re!(r"^[^/]*@").replace(&rest, "");
    if protocol.is_some() && rest.contains('@') {
        return None;
    }
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let path = path.trim_end_matches('/');
    let path = path.len().checked_sub(4).filter(|at| path.is_char_boundary(*at) && path[*at..].eq_ignore_ascii_case(".git")).map_or(path, |at| &path[..at]);
    Some(host.to_lowercase() + path)
}

#[cfg(test)]
#[path = "repo_id_test.rs"]
mod repo_id_test;
