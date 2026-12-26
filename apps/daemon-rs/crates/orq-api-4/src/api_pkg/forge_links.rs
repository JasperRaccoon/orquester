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

/// The GitHub link `href` names, or `None` for anything else (including GitHub pages that are not repo content).
pub fn parse_git_hub_link(href: &str) -> Option<GitHubLink> {
    todo!()
}

/// A GitLab MR (gitlab.com or a host with a `gitlab` label) or a Bitbucket Cloud PR.
pub fn parse_change_request_link(href: &str) -> Option<ChangeRequestLink> {
    todo!()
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
    todo!()
}

/// The pill's short label: `owner/repo#123` (`#123` inside the project's own repo), `owner/repo@abc1234`,
/// `repo › path/file.ts#L10-20`, and so on.
pub fn forge_link_label(link: &ForgeLink, context: Option<&ForgeLinkLabelContext>) -> String {
    todo!()
}

/// A longer description for the pill's `title`/accessible name: what the link is and where.
pub fn forge_link_description(link: &ForgeLink) -> String {
    todo!()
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
    todo!()
}

/// A stable cache key for a preview target (GitHub names are case-insensitive).
pub fn github_preview_key(target: &GitHubPreviewTarget) -> String {
    todo!()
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
