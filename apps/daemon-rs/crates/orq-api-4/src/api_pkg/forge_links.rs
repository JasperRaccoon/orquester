//! Port of packages/api/src/forge-links.ts
//!
//! Forge links: the GitHub URLs (and GitLab / Bitbucket change-request URLs) the agent chat renders as compact pills, and the daemon
//! route that reads a GitHub pull request, issue or commit behind one for its hover card.
//!
//! The parser is shared on purpose: the UI decides what a link looks like, and the daemon re-parses the same URL before it spends any
//! GitHub quota on it, so a client can never steer the daemon at anything but the GitHub REST resource the link names.
//!
//! Only `github.com` (and `www.github.com`) is GitHub here. A look-alike host (`github.com.example`, `evilgithub.com`, a userinfo trick
//! such as `https://github.com@example.com/`) or any port, credential or non-http(s) scheme is not a forge link and renders as the
//! plain link it is.

use rt::str16;
use rt::url::Url;
use rt::{Regex, re};
use serde::{Deserialize, Serialize};

// Parsed links

/// A `#L10`, `#L10-L20` or `#L10C3-L20C9` anchor on a blob link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubLineRange {
    pub start: i64,
    /// Absent for a single line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<i64>,
}

rt::string_enum! {
    /// The sub-page of a pull request a link opens.
    pub enum GitHubPullTab { Files = "files", Commits = "commits", Checks = "checks" }
}

/// What a GitHub link points at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum GitHubLinkTarget {
    Pull {
        number: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        tab: Option<GitHubPullTab>,
        /// The link points at one comment or review thread (`#discussion_r…`, `#issuecomment-…`).
        #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
        comment: bool,
    },
    Issue {
        number: i64,
        #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
        comment: bool,
    },
    Discussion {
        number: i64,
        #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
        comment: bool,
    },
    Commit {
        /// As written in the URL (7–40 hex digits), lowercased.
        sha: String,
        /// Set for `/pull/N/commits/<sha>`.
        #[serde(skip_serializing_if = "Option::is_none")]
        pull_number: Option<i64>,
    },
    Repo,
    Blob {
        /// The first segment after `blob/`. A branch with a slash in its name is ambiguous in a GitHub URL; the first segment is the
        /// common case.
        r#ref: String,
        /// Repo-relative, no leading slash.
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        lines: Option<GitHubLineRange>,
    },
    /// Never has lines.
    Tree {
        /// As `Blob`'s, after `tree/`.
        r#ref: String,
        /// Repo-relative, no leading slash; "" for the root.
        path: String,
    },
    Release {
        /// Absent: the releases list, or the latest release when `latest`.
        #[serde(skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
        latest: bool,
    },
    ActionsRun {
        run_id: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        job_id: Option<i64>,
    },
}

/// A link into a GitHub repository. One flat JSON object, with `forge: "github"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "forge", rename = "github")]
pub struct GitHubLink {
    /// The URL as parsed (normalized by `URL`).
    pub url: String,
    /// As written in the URL (GitHub is case-insensitive; compare lowercased).
    pub owner: String,
    pub repo: String,
    #[serde(flatten)]
    pub target: GitHubLinkTarget,
}

rt::string_enum! {
    /// [`ChangeRequestLink::forge`].
    pub enum ChangeRequestForge { Gitlab = "gitlab", Bitbucket = "bitbucket" }
}

/// A GitLab merge request or a Bitbucket pull request: a styled pill, never fetched. Its JSON has `kind: "pull"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename = "pull")]
pub struct ChangeRequestLink {
    pub forge: ChangeRequestForge,
    pub url: String,
    pub host: String,
    /// The project path, e.g. `group/sub/project` or `workspace/repo`.
    pub repository: String,
    pub number: i64,
}

/// Any forge link, told apart by `forge`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ForgeLink {
    GitHub(GitHubLink),
    ChangeRequest(ChangeRequestLink),
}

impl ForgeLink {
    /// The `forge` literal.
    pub const fn forge(&self) -> &'static str {
        match self {
            Self::GitHub(_) => "github",
            Self::ChangeRequest(link) => link.forge.as_str(),
        }
    }
}

// The parser

/// GitHub logins: alphanumerics and single hyphens, never leading with one, at most 39.
fn owner_pattern() -> &'static Regex {
    re!(r"^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$")
}
fn repo_pattern() -> &'static Regex {
    re!(r"^[A-Za-z0-9._-]{1,100}$")
}
fn sha_pattern() -> &'static Regex {
    re!(r"^[0-9a-f]{7,40}$", "i")
}
/// Anchors that point at one comment or review thread of an issue, PR or discussion.
fn comment_anchor_pattern() -> &'static Regex {
    re!(r"^(?:discussion_r\d+|issuecomment-\d+|pullrequestreview-\d+|discussioncomment-\d+|r\d+)$")
}

/// First path segments that are GitHub's own pages, not an owner. A link to `github.com/settings/tokens` is no repository.
const RESERVED_OWNERS: &[&str] = &[
    "about",
    "account",
    "apps",
    "codespaces",
    "collections",
    "contact",
    "customer-stories",
    "dashboard",
    "discussions",
    "enterprise",
    "events",
    "explore",
    "features",
    "issues",
    "join",
    "login",
    "logout",
    "marketplace",
    "new",
    "notifications",
    "orgs",
    "organizations",
    "pricing",
    "pulls",
    "readme",
    "search",
    "security",
    "sessions",
    "settings",
    "signup",
    "site",
    "sponsors",
    "stars",
    "team",
    "topics",
    "trending",
    "users",
];

fn parse_http_url(href: &str) -> Option<Url> {
    if href.is_empty() || str16::len(href) > 4096 {
        return None;
    }
    let url = Url::parse(str16::trim(href)).ok()?;
    if url.protocol() != "https:" && url.protocol() != "http:" {
        return None;
    }
    // A credential or a port is never a forge's own web URL.
    let bare = url.username().is_empty() && url.password().is_empty() && url.port().is_empty();
    bare.then_some(url)
}

fn path_segments(url: &Url) -> Option<Vec<String>> {
    let mut raw: Vec<&str> = url.pathname().split('/').skip(1).collect();
    if raw.last() == Some(&"") {
        raw.pop();
    }
    let decode = |segment: &str| {
        let decoded = rt::uri::decode_uri_component(segment).ok()?;
        // An empty segment (`//`) or a traversal segment is no forge route.
        (!decoded.is_empty() && decoded != "." && decoded != "..").then_some(decoded)
    };
    raw.into_iter().map(decode).collect()
}

fn anchor_of(url: &Url) -> String {
    let hash = url.hash();
    rt::uri::decode_uri_component(hash.strip_prefix('#').unwrap_or(hash)).unwrap_or_default()
}

fn parse_number(value: Option<&str>) -> Option<i64> {
    let value = value.filter(|value| re!(r"^[1-9]\d{0,9}$").test(value))?;
    value.parse().ok()
}

fn parse_lines(anchor: &str) -> Option<GitHubLineRange> {
    let found = re!(r"^L(\d{1,7})(?:C\d{1,5})?(?:-L(\d{1,7})(?:C\d{1,5})?)?$").exec(anchor)?;
    let start: i64 = found.get(1)?.parse().ok()?;
    let end: Option<i64> = found.get(2).and_then(|end| end.parse().ok());
    if start < 1 {
        return None;
    }
    Some(match end {
        Some(end) if end > start => GitHubLineRange { start, end: Some(end) },
        Some(end) if end < start => GitHubLineRange { start: end, end: Some(start) },
        _ => GitHubLineRange { start, end: None },
    })
}

/// Lowercased, without a trailing dot.
fn bare_host(hostname: &str) -> String {
    let host = hostname.to_lowercase();
    host.strip_suffix('.').map(str::to_owned).unwrap_or(host)
}

fn is_github_host(hostname: &str) -> bool {
    let host = bare_host(hostname);
    host == "github.com" || host == "www.github.com"
}

/// The GitHub link `href` names, or `None` for anything else (including GitHub pages that are not repo content).
pub fn parse_git_hub_link(href: &str) -> Option<GitHubLink> {
    let url = parse_http_url(href)?;
    if !is_github_host(url.hostname()) {
        return None;
    }
    let segments = path_segments(&url)?;
    let [owner, raw_repo, tail @ ..] = segments.as_slice() else { return None };
    let (section, rest) = tail.split_first().map_or((None, tail), |(section, rest)| (Some(section.as_str()), rest));
    if !owner_pattern().test(owner) || RESERVED_OWNERS.contains(&owner.to_lowercase().as_str()) {
        return None;
    }
    let repo = if section.is_none() { rt::re!(r"\.git$", "i").replace(raw_repo, "") } else { raw_repo.clone() };
    if !repo_pattern().test(&repo) || repo == "." || repo == ".." {
        return None;
    }

    let anchor = anchor_of(&url);
    let comment = comment_anchor_pattern().test(&anchor);
    let part = |index: usize| rest.get(index).map(String::as_str);
    let target = match section {
        None => GitHubLinkTarget::Repo,
        Some("pull") => {
            let number = parse_number(part(0))?;
            match (part(1), part(2)) {
                (None, _) => GitHubLinkTarget::Pull { number, tab: None, comment },
                (Some("commits"), Some(sha)) => {
                    if !sha_pattern().test(sha) || rest.len() > 3 {
                        return None;
                    }
                    GitHubLinkTarget::Commit { sha: sha.to_lowercase(), pull_number: Some(number) }
                }
                (Some(tab), _) => {
                    let tab = match tab {
                        // GitHub's newer review UI names the diff tab `changes`.
                        "files" | "changes" => GitHubPullTab::Files,
                        "commits" => GitHubPullTab::Commits,
                        "checks" => GitHubPullTab::Checks,
                        _ => return None,
                    };
                    // `/files/<sha>..<sha>` and similar narrow the same tab.
                    GitHubLinkTarget::Pull { number, tab: Some(tab), comment }
                }
            }
        }
        Some(section @ ("issues" | "discussions")) => {
            let number = parse_number(part(0))?;
            if rest.len() > 1 {
                return None;
            }
            if section == "issues" { GitHubLinkTarget::Issue { number, comment } } else { GitHubLinkTarget::Discussion { number, comment } }
        }
        Some("commit") => {
            let sha = part(0)?;
            if !sha_pattern().test(sha) || rest.len() > 1 {
                return None;
            }
            GitHubLinkTarget::Commit { sha: sha.to_lowercase(), pull_number: None }
        }
        Some(section @ ("blob" | "tree")) => {
            let r#ref = part(0)?.to_owned();
            let path = rest[1..].join("/");
            if section == "tree" {
                GitHubLinkTarget::Tree { r#ref, path }
            } else if path.is_empty() {
                return None;
            } else {
                GitHubLinkTarget::Blob { r#ref, path, lines: parse_lines(&anchor) }
            }
        }
        Some("releases") => match (part(0), rest.len()) {
            (None, _) => GitHubLinkTarget::Release { tag: None, latest: false },
            (Some("latest"), 1) => GitHubLinkTarget::Release { tag: None, latest: true },
            (Some("tag"), 2..) => GitHubLinkTarget::Release { tag: Some(rest[1..].join("/")), latest: false },
            _ => return None,
        },
        Some("actions") => {
            if part(0) != Some("runs") {
                return None;
            }
            let run_id = parse_number(part(1))?;
            // `/attempts/N` and `/workflow` stay on the same run.
            let job_id = if part(2) == Some("job") { Some(parse_number(part(3))?) } else { None };
            GitHubLinkTarget::ActionsRun { run_id, job_id }
        }
        Some(_) => return None,
    };
    Some(GitHubLink { url: url.href().to_owned(), owner: owner.clone(), repo, target })
}

fn host_has_label(hostname: &str, apex: &str, label: &str) -> bool {
    let host = bare_host(hostname);
    host == apex || host.split('.').any(|part| part == label)
}

/// A GitLab MR (gitlab.com or a host with a `gitlab` label) or a Bitbucket Cloud PR.
pub fn parse_change_request_link(href: &str) -> Option<ChangeRequestLink> {
    let url = parse_http_url(href)?;
    let host = bare_host(url.hostname());
    let segments = path_segments(&url)?;
    let part = |index: usize| segments.get(index).map(String::as_str);

    if host_has_label(&host, "gitlab.com", "gitlab") {
        let marker = segments.iter().position(|segment| segment == "-").filter(|marker| *marker >= 2)?;
        if part(marker + 1) != Some("merge_requests") {
            return None;
        }
        let number = parse_number(part(marker + 2))?;
        let repository = &segments[..marker];
        if !repository.iter().all(|segment| repo_pattern().test(segment)) {
            return None;
        }
        let repository = repository.join("/");
        return Some(ChangeRequestLink { forge: ChangeRequestForge::Gitlab, url: url.href().to_owned(), host, repository, number });
    }
    if host == "bitbucket.org" || host == "www.bitbucket.org" {
        let (workspace, repo) = (part(0)?, part(1)?);
        let number = parse_number(part(3))?;
        if part(2) == Some("pull-requests") && repo_pattern().test(workspace) && repo_pattern().test(repo) {
            return Some(ChangeRequestLink {
                forge: ChangeRequestForge::Bitbucket,
                url: url.href().to_owned(),
                host: "bitbucket.org".to_owned(),
                repository: format!("{workspace}/{repo}"),
                number,
            });
        }
    }
    None
}

/// Any forge link the chat renders as a pill, or `None` for a plain link.
pub fn parse_forge_link(href: &str) -> Option<ForgeLink> {
    parse_git_hub_link(href).map(ForgeLink::GitHub).or_else(|| parse_change_request_link(href).map(ForgeLink::ChangeRequest))
}

// Labels

/// Where a link is shown.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ForgeLinkLabelContext {
    /// The current project's `ProjectSummary.repo_key` (lowercased `host/owner/repo`). A link into that repo drops its `owner/repo`, as
    /// GitHub does in its own threads.
    pub current_repo_key: Option<String>,
}

/// The link is into the project's own GitHub repository.
pub fn is_current_repo(link: &GitHubLink, context: Option<&ForgeLinkLabelContext>) -> bool {
    let key = context.and_then(|context| context.current_repo_key.as_deref());
    key.is_some_and(|key| key.to_lowercase() == format!("github.com/{}/{}", link.owner, link.repo).to_lowercase())
}

const PATH_LABEL_SEGMENTS: usize = 3;

fn short_path(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() > PATH_LABEL_SEGMENTS {
        format!("…/{}", segments[segments.len() - PATH_LABEL_SEGMENTS..].join("/"))
    } else {
        path.to_owned()
    }
}

fn short_sha(sha: &str) -> String {
    str16::slice(sha, 0, 7).into_owned()
}

fn lines_label(lines: Option<&GitHubLineRange>) -> String {
    match lines {
        None => String::new(),
        Some(GitHubLineRange { start, end: None }) => format!("#L{start}"),
        Some(GitHubLineRange { start, end: Some(end) }) => format!("#L{start}-{end}"),
    }
}

/// The pill's short label: `owner/repo#123` (`#123` inside the project's own repo), `owner/repo@abc1234`,
/// `repo › path/file.ts#L10-20`, and so on.
pub fn forge_link_label(link: &ForgeLink, context: Option<&ForgeLinkLabelContext>) -> String {
    let link = match link {
        ForgeLink::GitHub(link) => link,
        ForgeLink::ChangeRequest(link) => {
            let mark = if link.forge == ChangeRequestForge::Gitlab { "!" } else { "#" };
            return format!("{}{mark}{}", link.repository, link.number);
        }
    };
    let own = is_current_repo(link, context);
    let full = format!("{}/{}", link.owner, link.repo);
    let prefix = if own { "" } else { &full };
    let scoped = if own { String::new() } else { format!("{} › ", link.repo) };
    let comment_suffix = |comment: bool| if comment { " (comment)" } else { "" };
    match &link.target {
        GitHubLinkTarget::Pull { number, tab, comment } => {
            let suffix = match tab {
                Some(GitHubPullTab::Files) => " (files)",
                Some(GitHubPullTab::Commits) => " (commits)",
                Some(GitHubPullTab::Checks) => " (checks)",
                None => comment_suffix(*comment),
            };
            format!("{prefix}#{number}{suffix}")
        }
        GitHubLinkTarget::Issue { number, comment } | GitHubLinkTarget::Discussion { number, comment } => {
            format!("{prefix}#{number}{}", comment_suffix(*comment))
        }
        GitHubLinkTarget::Commit { sha, .. } => {
            if own {
                short_sha(sha)
            } else {
                format!("{full}@{}", short_sha(sha))
            }
        }
        GitHubLinkTarget::Repo => full,
        GitHubLinkTarget::Blob { path, lines, .. } => format!("{scoped}{}{}", short_path(path), lines_label(lines.as_ref())),
        GitHubLinkTarget::Tree { r#ref, path } => {
            if path.is_empty() {
                format!("{} › {ref}", link.repo)
            } else {
                format!("{scoped}{}/", short_path(path))
            }
        }
        GitHubLinkTarget::Release { tag, latest } => {
            format!("{scoped}{}", tag.as_deref().unwrap_or(if *latest { "latest release" } else { "releases" }))
        }
        GitHubLinkTarget::ActionsRun { run_id, job_id } => {
            format!("{scoped}run {run_id}{}", job_id.map_or_else(String::new, |job_id| format!(" › job {job_id}")))
        }
    }
}

/// A longer description for the pill's `title`/accessible name: what the link is and where.
pub fn forge_link_description(link: &ForgeLink) -> String {
    let link = match link {
        ForgeLink::GitHub(link) => link,
        ForgeLink::ChangeRequest(request) => {
            let what = if request.forge == ChangeRequestForge::Gitlab { "GitLab merge request" } else { "Bitbucket pull request" };
            return format!("{what} {}", forge_link_label(link, None));
        }
    };
    let full = format!("{}/{}", link.owner, link.repo);
    match &link.target {
        GitHubLinkTarget::Pull { number, .. } => format!("Pull request {full}#{number}"),
        GitHubLinkTarget::Issue { number, .. } => format!("Issue {full}#{number}"),
        GitHubLinkTarget::Discussion { number, .. } => format!("Discussion {full}#{number}"),
        GitHubLinkTarget::Commit { sha, pull_number } => {
            let pull = pull_number.map_or_else(String::new, |number| format!(" (pull request #{number})"));
            format!("Commit {} in {full}{pull}", short_sha(sha))
        }
        GitHubLinkTarget::Repo => format!("Repository {full}"),
        GitHubLinkTarget::Blob { r#ref, path, lines } => format!("File {path}{} at {ref} in {full}", lines_label(lines.as_ref())),
        GitHubLinkTarget::Tree { r#ref, path } => {
            format!("Folder {} at {ref} in {full}", if path.is_empty() { "/" } else { path })
        }
        GitHubLinkTarget::Release { tag, latest } => match rt::json::non_empty(tag.as_deref()) {
            Some(tag) => format!("Release {tag} of {full}"),
            None if *latest => format!("Latest release of {full}"),
            None => format!("Releases of {full}"),
        },
        GitHubLinkTarget::ActionsRun { run_id, job_id } => {
            format!("Actions run {run_id}{} in {full}", job_id.map_or_else(String::new, |job_id| format!(", job {job_id}")))
        }
    }
}

// The preview route

/// What the daemon can read for a link: a numbered issue-or-PR, or a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GitHubPreviewTarget {
    Pull { owner: String, repo: String, number: i64 },
    Issue { owner: String, repo: String, number: i64 },
    Commit { owner: String, repo: String, sha: String },
}

impl GitHubPreviewTarget {
    /// The `kind` literal.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Pull { .. } => "pull",
            Self::Issue { .. } => "issue",
            Self::Commit { .. } => "commit",
        }
    }
    pub fn owner(&self) -> &str {
        match self {
            Self::Pull { owner, .. } | Self::Issue { owner, .. } | Self::Commit { owner, .. } => owner,
        }
    }
    pub fn repo(&self) -> &str {
        match self {
            Self::Pull { repo, .. } | Self::Issue { repo, .. } | Self::Commit { repo, .. } => repo,
        }
    }
}

/// The metadata a link can carry, or `None` (repos, files, releases, runs, discussions and other forges render without a fetch).
/// `/issues/N` stays an issue target; the daemon answers a pull request preview when N is one.
pub fn github_preview_target(link: &ForgeLink) -> Option<GitHubPreviewTarget> {
    let ForgeLink::GitHub(link) = link else { return None };
    let (owner, repo) = (link.owner.clone(), link.repo.clone());
    match &link.target {
        GitHubLinkTarget::Pull { number, .. } => Some(GitHubPreviewTarget::Pull { owner, repo, number: *number }),
        GitHubLinkTarget::Issue { number, .. } => Some(GitHubPreviewTarget::Issue { owner, repo, number: *number }),
        GitHubLinkTarget::Commit { sha, .. } => Some(GitHubPreviewTarget::Commit { owner, repo, sha: sha.clone() }),
        _ => None,
    }
}

/// A stable cache key for a preview target (GitHub names are case-insensitive).
pub fn github_preview_key(target: &GitHubPreviewTarget) -> String {
    let repo = format!("{}/{}", target.owner(), target.repo()).to_lowercase();
    match target {
        GitHubPreviewTarget::Commit { sha, .. } => format!("commit:{repo}@{}", sha.to_lowercase()),
        GitHubPreviewTarget::Pull { number, .. } | GitHubPreviewTarget::Issue { number, .. } => format!("{}:{repo}#{number}", target.kind()),
    }
}

/// TS `githubLinkRoutes`.
pub mod github_link_routes {
    /// GET `?url=<github url>[&projectPath=<abs project dir>]` → `GitHubLinkPreviewResponse`. `projectPath` picks the git account bound
    /// to that project's workspace for the read; without one (or with no token) the daemon reads anonymously. Refusals are
    /// `GitHubLinkPreviewError`.
    pub const PREVIEW: &str = "/api/github/link-preview";
}

rt::string_enum! {
    /// GitHub's own state model, flattened: a draft PR is `draft`, a merged one `merged`.
    pub enum GitHubItemState { Open = "open", Draft = "draft", Merged = "merged", Closed = "closed" }
}

/// Check runs on a pull request's head commit (one call; first 100 runs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitHubChecksSummary {
    pub total: i64,
    pub passed: i64,
    pub failed: i64,
    /// Queued or in progress.
    pub pending: i64,
    /// Skipped, neutral, or stale.
    pub skipped: i64,
}

/// [`GitHubLinkPreview::Pull`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubPullPreview {
    pub owner: String,
    pub repo: String,
    pub number: i64,
    pub url: String,
    pub title: String,
    pub state: GitHubItemState,
    /// Login; null for a deleted account ("ghost").
    pub author: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
    /// Conversation comments plus review comments.
    pub comments: i64,
    /// Null when the preview came from the issues endpoint and the PR could not be read.
    pub head_ref: Option<String>,
    pub base_ref: Option<String>,
    /// `owner:branch` when the head lives in a fork.
    pub head_label: Option<String>,
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
    pub changed_files: Option<i64>,
    /// Only read for an open or draft PR; null when not read or not readable.
    pub checks: Option<GitHubChecksSummary>,
}

rt::string_enum! {
    /// [`GitHubIssuePreview::state`].
    pub enum GitHubIssueState { Open = "open", Closed = "closed" }
}
rt::string_enum! {
    /// [`GitHubIssuePreview::state_reason`].
    pub enum GitHubIssueStateReason { Completed = "completed", NotPlanned = "not_planned" }
}

/// [`GitHubLinkPreview::Issue`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubIssuePreview {
    pub owner: String,
    pub repo: String,
    pub number: i64,
    pub url: String,
    pub title: String,
    pub state: GitHubIssueState,
    /// Why a closed issue closed; null when open or unstated.
    pub state_reason: Option<GitHubIssueStateReason>,
    pub author: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub closed_at: Option<String>,
    pub comments: i64,
}

/// [`GitHubLinkPreview::Commit`].
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitHubCommitPreview {
    pub owner: String,
    pub repo: String,
    /// The full 40-digit SHA.
    pub sha: String,
    pub url: String,
    /// The message's first line.
    pub title: String,
    /// The rest of the message, trimmed and capped at [`GITHUB_COMMIT_BODY_MAX`] characters.
    pub body: String,
    /// GitHub login when the author maps to an account, else the git author name.
    pub author: Option<String>,
    pub authored_at: Option<String>,
    pub committed_at: Option<String>,
}

/// What the daemon read behind a link. The three structs do not carry their `kind`: it is this enum's tag.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GitHubLinkPreview {
    Pull(GitHubPullPreview),
    Issue(GitHubIssuePreview),
    Commit(GitHubCommitPreview),
}

/// In UTF-16 units.
pub const GITHUB_COMMIT_BODY_MAX: usize = 600;
/// In UTF-16 units.
pub const GITHUB_TITLE_MAX: usize = 300;

/// GET `github_link_routes::PREVIEW`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubLinkPreviewResponse {
    pub preview: GitHubLinkPreview,
}

rt::string_enum! {
    pub enum GitHubLinkPreviewErrorCode {
        /// 400: not a GitHub PR, issue or commit URL.
        InvalidLink = "INVALID_LINK",
        /// 404: missing, or private and no stored account can read it.
        NotFound = "NOT_FOUND",
        /// 429: GitHub's quota for this credential is spent; `retry_after_ms` when known.
        RateLimited = "RATE_LIMITED",
        /// 502: GitHub unreachable or answered with an error.
        Upstream = "UPSTREAM",
    }
}

/// The body of a refused preview (a wire shape, not an error class).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubLinkPreviewError {
    pub code: GitHubLinkPreviewErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<i64>,
}

#[cfg(test)]
#[path = "forge_links_test.rs"]
mod forge_links_test;
