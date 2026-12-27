//! Port of packages/api/src/index.ts
//!
//! The `@orquester/api` root: the daemon's wire types that have no module of their own, its reference API client, and every other
//! module of the package, whichever crate holds it.
//!
//! One name collides: the chat design uses T3 Code's `RuntimeMode`, which means the *permission* mode, while this module's
//! [`RuntimeMode`] means the *client platform*. The local declaration wins here, so from this module the permission mode is
//! `AgentRuntimeMode`; importing from `orq_api_agent_chat_13::api_pkg::agent_chat` gives T3's spelling of both it and everything else.
//!
//! Every plain object here reads a missing field as its `Default`, since TS only ever casts these shapes, unless its container
//! attribute has no `default`: there a missing discriminating field is an error. A closed string union still refuses an unknown
//! spelling, so a route that answers its own error for one looks at the raw body first.

pub mod agent_profile;
pub mod agent_ssh;
pub mod box_tools;
pub mod changed_file_kind;
pub mod connection;
pub mod prompt_variables;
pub mod self_update;
pub mod session_profiles;
pub mod speech;
pub mod tailnet;
pub mod tailnet_address;
pub mod terminal_stream;

pub use self::speech::*;
pub use orq_api_agent_chat_13::api_pkg::agent_chat::*;
pub use orq_api_3::api_pkg::auth::*;
pub use orq_api_3::api_pkg::saved_prompts::*;
pub use orq_api_3::api_pkg::repo_identities::*;
pub use orq_api_4::api_pkg::forge_links::*;
pub use self::terminal_stream::*;
pub use self::changed_file_kind::*;
pub use orq_api_3::api_pkg::secret_files::*;
pub use orq_api_3::api_pkg::secrets::*;
pub use self::agent_profile::*;
pub use self::session_profiles::*;
pub use orq_api_3::api_pkg::storage::*;
pub use self::prompt_variables::*;
pub use orq_api_workflows_5::api_pkg::workflows::*;
pub use orq_api_4::api_pkg::desktops::*;
pub use orq_api_4::api_pkg::plugins::*;
pub use orq_api_4::api_pkg::knowledge::*;
pub use orq_api_4::api_pkg::gpt_image::*;
pub use orq_api_3::api_pkg::devices::*;
pub use orq_api_1::api_pkg::boxes::*;
pub use orq_api_1::api_pkg::box_protocol::*;
// Tailnet machines, agent SSH and the daemon's own Tailscale (spec 2026-11-22-tailnet-machines-and-agent-ssh-design.md).
pub use orq_api_2::api_pkg::machines::*;
pub use self::agent_ssh::*;
pub use self::tailnet::*;
// boxes: temporary boxes for agent chats (routes behind the box MCP tools).
pub use self::box_tools::*;
pub use orq_api_4::api_pkg::agent_tools::*;
pub use self::connection::*;
pub use self::self_update::*;

pub use orq_api_agent_chat_13::api_pkg::agent_chat::{
    BackgroundLiveness as AgentChatBackgroundLiveness, LatestTurnSummary as AgentChatLatestTurnSummary,
    ThreadSessionStatus as AgentChatThreadSessionStatus,
};

// `saved_prompts` names an enum for a union TS writes inline; `prompt-variables.ts` exports the interface of that name.
pub use self::prompt_variables::PromptVariableSource;
pub use orq_api_3::api_pkg::saved_prompts::PromptVariableSource as PromptVariableSpecSource;

use async_trait::async_trait;
use indexmap::IndexMap;
use orq_config_3::config_pkg::{ClientConfig, DaemonConfig};
use rt::fetch::{BodyInit, FetchFn, RequestInit, Response};
use rt::uri::encode_uri_component;
use rt::url::{Url, UrlSearchParams};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

rt::string_enum! {
    pub enum RuntimeMode { DesktopLocal = "desktop-local", DesktopRemote = "desktop-remote", WebRemote = "web-remote" }
}
default_is!(RuntimeMode::DesktopLocal);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HealthResponse {
    pub ok: bool,
    /// `ORQUESTER_SERVICE`; absent on daemons that predate it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// The daemon's `ORQUESTER_PROTOCOL_VERSION`; absent on daemons that predate it.
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub protocol: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerCapabilities {
    pub terminals: bool,
    pub sessions: bool,
    pub agents: bool,
    pub docker: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerInfoResponse {
    pub name: String,
    /// The running daemon's version (the repository's package.json); null when unreadable. Absent from older daemons.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub version: Option<Option<String>>,
    /// The git commit the daemon runs (full sha), read once at boot; null when unknown. Absent from older daemons.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub commit: Option<Option<String>>,
    pub data_dir: String,
    pub workspaces_dir: String,
    /// The daemon's `ORQUESTER_PROTOCOL_VERSION`; absent on daemons that predate it.
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub protocol: Option<i64>,
    /// `commit` shortened to 12 characters for display (connection diagnostics); null when unknown. Absent on older daemons.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub build: Option<Option<String>>,
    /// The build of the web app this daemon serves on this transport: the short commit its web build wrote to the dist's
    /// `build-id` file, which equals the page's own build when the page is current. Null when the transport serves no web app
    /// (the unix socket) or the dist has no valid `build-id`. Absent on older daemons.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub web_build: Option<Option<String>>,
    pub capabilities: ServerCapabilities,
}

/// A workspace is a top-level directory inside the daemon `workspacesDir`. `(workspacesDir)/<name>` => workspace "name".
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceSummary {
    pub name: String,
    pub path: String,
    /// Every project directory on disk, archived ones included.
    #[serde(with = "rt::serde_ext::int")]
    pub project_count: i64,
    /// How many of `projectCount` are archived (and therefore filtered out of the sidebar). Absent on older daemons = 0.
    /// Clients that render a count of *visible* projects subtract this.
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub archived_project_count: Option<i64>,
    /// Git account this workspace is bound to, from workspaces.json. `null`/absent = no binding (default git identity). The
    /// UI resolves the id to a label from its accounts store; this contract carries only the id.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub git_account_id: Option<Option<String>>,
    /// The bound git account's public identity (unified MCP design 2026-10-15 §5.5): label, login, provider: never a key, key
    /// path or token. `null` with no binding (or an account that no longer exists); absent from daemons that predate the
    /// field. Filled by joining `gitAccountId` with the accounts store (`/api/accounts`); `list_projects` (Task 9) does the
    /// join.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub git_account: Option<Option<WorkspaceGitAccount>>,
    /// ISO creation timestamp from workspaces.json, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// Hidden from the sidebar lists (workspaces.json flag). Absent = false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_archived: Option<bool>,
}

/// A workspace's git identity as tools and lists may show it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceGitAccount {
    pub label: String,
    pub login: String,
    pub provider: GitProviderId,
}

rt::string_enum! {
    /// [`ProjectCloneOutcome::transport`].
    pub enum ProjectCloneTransport { Ssh = "ssh", Https = "https" }
}
default_is!(ProjectCloneTransport::Ssh);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectCloneOutcome {
    pub transport: ProjectCloneTransport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// A project is a sub-directory of a workspace directory. `(workspacesDir)/<workspace>/<name>` => project "name".
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectSummary {
    pub name: String,
    pub workspace: String,
    pub path: String,
    /// Hidden from the sidebar lists (workspaces.json flag). Absent = false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_archived: Option<bool>,
    /// Opaque identity of the git repository the project is a checkout of: the normalized `origin` URL when the repo has one,
    /// else the realpathed main checkout root (a linked worktree resolves to its main repo): so sibling clones and worktrees
    /// of one repo share the value. Its last path segment is the repo's display name. Absent when the project is not a git
    /// checkout, detection failed, or the daemon predates the field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    /// Canonical key of the repo behind the checkout's `origin` remote: lowercased `host/owner/repo`, host aliases folded
    /// (`repoKeyOf`). The sidebar groups by it and repo identities (`repo-identities.ts`) are keyed by it. Absent when the
    /// project has no parseable remote `origin` (not a git checkout, a local-only repo, or an older daemon).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_key: Option<String>,
    /// The remote's `owner/repo` in its original case: the repo group's default label. Set with `repoKey`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_name: Option<String>,
    /// The `origin` URL with any credentials removed (`stripUrlCredentials`), for a fresh clone of the same repo. Set with
    /// `repoKey`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clone_url: Option<String>,
    /// Only on the answer to a create-project request that cloned (`source: "clone"` / `"create"`): the transport the clone
    /// went over, and a notice when it is not the one it started on (the SSH key was refused, so it was cloned over HTTPS).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clone: Option<ProjectCloneOutcome>,
    /// Set when the project runs in a box (Ephemeral AI VMs plugin, spec 2026-10-19 §8). Absent = this host. For a box
    /// project the repo fields above come from the project's record, since the host directory is only a stub.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#box: Option<ProjectBoxInfo>,
}

/// One entry of the daemon-owned recent-projects list (GET /api/projects/recent), newest first. Server-side so every device
/// sees the same list.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecentProjectSummary {
    pub workspace: String,
    pub name: String,
    pub path: String,
    /// ISO timestamp of the most recent interaction.
    pub last_interacted_at: String,
    #[serde(with = "rt::serde_ext::int")]
    pub interaction_count: i64,
    /// Behind the archive curtain (the project is in its workspace's `archivedProjects`, or the whole workspace is archived).
    /// Absent = false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_archived: Option<bool>,
}

/// Body of POST /api/projects/recent: marks one interaction with `path`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarkRecentProjectRequest {
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateWorkspaceRequest {
    pub name: String,
    /// Optional git account to bind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_account_id: Option<String>,
}

/// Body for PUT /api/workspaces/:workspace. Update-shaped so future fields can join without a new route; today only the
/// archive flag is settable.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateWorkspaceRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_archived: Option<bool>,
}

/// Body for PUT /api/workspaces/:workspace/projects/:project.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateProjectRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_archived: Option<bool>,
}

/// Body for PUT /api/config/daemon/protect-archived: the one daemon-config field writable over remote HTTP (it guards a UI
/// curtain, not daemon security posture; see the spec).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetProtectArchivedRequest {
    pub enabled: bool,
}

rt::string_enum! {
    /// Which git-hosting provider an account belongs to.
    pub enum GitProviderId { Github = "github", BitbucketCloud = "bitbucket-cloud", BitbucketServer = "bitbucket-server" }
}
default_is!(GitProviderId::Github);

/// Public view of a connected git account. Deliberately omits `keyPath`, the provider `token`, and any private-key material:
/// the daemon never returns where/what the private key is, nor the token (only `repoAccess` reflects it).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountSummary {
    pub id: String,
    pub label: String,
    pub provider: GitProviderId,
    pub login: String,
    /// @deprecated mirror of `login` for stale clients.
    pub github_login: String,
    /// Display host ("github.com", "bitbucket.org", or the DC host[:port]).
    pub host: String,
    pub git_name: String,
    pub git_email: String,
    /// OpenSSH public key (safe to display/copy).
    pub public_key: String,
    /// True when a provider token is persisted for this account (`!!account.token`), enabling repo list/create. The token
    /// itself is never returned.
    pub repo_access: bool,
    /// ISO expiry of the stored token, when the provider issues expiring tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_expires_at: Option<String>,
    /// DC manual key-upload pending; `manualKeyUrl` deep-links the paste page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_pending: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual_key_url: Option<String>,
    pub created_at: String,
}

/// Body for `POST /api/accounts`, discriminated on `provider` (optional and defaulting to "github" so existing callers keep
/// working unchanged).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "provider", rename_all_fields = "camelCase")]
pub enum CreateAccountRequest {
    /// Also what a body without `provider` reads as.
    #[serde(rename = "github")]
    Github { label: String, token: String },
    #[serde(rename = "bitbucket-cloud")]
    BitbucketCloud {
        label: String,
        email: String,
        token: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        token_expires_at: Option<String>,
    },
    #[serde(rename = "bitbucket-server")]
    BitbucketServer {
        label: String,
        base_url: String,
        username: String,
        token: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        ca_cert_pem: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        token_expires_at: Option<String>,
    },
}
impl CreateAccountRequest {
    /// `provider`, "github" when the body had none.
    pub fn provider(&self) -> GitProviderId {
        match self {
            CreateAccountRequest::Github { .. } => GitProviderId::Github,
            CreateAccountRequest::BitbucketCloud { .. } => GitProviderId::BitbucketCloud,
            CreateAccountRequest::BitbucketServer { .. } => GitProviderId::BitbucketServer,
        }
    }
}
impl<'de> Deserialize<'de> for CreateAccountRequest {
    /// A missing string reads as "", which the accounts service refuses with its own message.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Fields {
            #[serde(default)]
            provider: Option<GitProviderId>,
            #[serde(default)]
            label: Option<String>,
            #[serde(default)]
            email: Option<String>,
            #[serde(default)]
            base_url: Option<String>,
            #[serde(default)]
            username: Option<String>,
            #[serde(default)]
            token: Option<String>,
            #[serde(default)]
            ca_cert_pem: Option<String>,
            #[serde(default)]
            token_expires_at: Option<String>,
        }
        let body = Fields::deserialize(deserializer)?;
        let (label, token) = (body.label.unwrap_or_default(), body.token.unwrap_or_default());
        Ok(match body.provider.unwrap_or(GitProviderId::Github) {
            GitProviderId::Github => CreateAccountRequest::Github { label, token },
            GitProviderId::BitbucketCloud => CreateAccountRequest::BitbucketCloud {
                label,
                email: body.email.unwrap_or_default(),
                token,
                token_expires_at: body.token_expires_at,
            },
            GitProviderId::BitbucketServer => CreateAccountRequest::BitbucketServer {
                label,
                base_url: body.base_url.unwrap_or_default(),
                username: body.username.unwrap_or_default(),
                token,
                ca_cert_pem: body.ca_cert_pem,
                token_expires_at: body.token_expires_at,
            },
        })
    }
}

/// Result of `POST /api/accounts/:id/test` (an `ssh -T` probe against the account's provider).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountTestResult {
    pub ok: bool,
    /// Provider login parsed from the SSH greeting, when ok.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// Human-readable detail (success greeting or failure reason).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A repository the account can reach, as projected by `GET /api/accounts/:id/repos`. Carries only what the create-project
/// picker needs; the clone prefers `sshUrl` (token never enters a clone URL/argv).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RepoSummary {
    /// "owner/name".
    pub full_name: String,
    pub owner: String,
    pub name: String,
    pub r#private: bool,
    /// SSH clone URL (provider-specific form).
    pub ssh_url: String,
    /// HTTPS clone URL (fallback transport when SSH is unavailable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub https_url: Option<String>,
    pub default_branch: String,
    pub description: Option<String>,
}

rt::string_enum! {
    /// [`OwnerSummary::kind`].
    pub enum OwnerKind {
        User = "user",
        Org = "org",
        Workspace = "workspace",
        Project = "project",
    }
}
default_is!(OwnerKind::User);

/// An owner a repo can be created under (user, GitHub org, BB workspace/project).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OwnerSummary {
    pub id: String,
    pub label: String,
    pub kind: OwnerKind,
}

/// Body for `POST /api/workspaces/:workspace/projects`. Discriminated on `source`, which is OPTIONAL and defaults to "empty"
/// so existing callers (the "New Folder"/name-only path) keep working unchanged. Repo modes resolve the git account from the
/// workspace's `gitAccountId`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProjectRequest {
    #[serde(flatten)]
    pub source: CreateProjectSource,
    /// Where the project runs. Absent or `{ kind: "host" }` = this host (Ephemeral AI VMs spec §8.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<ProjectLocationRequest>,
    // boxes: the Template tab's command for a project created in a box.
    /// Box locations only: the Template tab's assembled scaffold command. On the host the client types it into a setup terminal itself;
    /// for a box the daemon types it into the box project's first terminal once setup is done (spec §8.2 step 5). Ignored for
    /// `{ kind: "host" }`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_command: Option<String>,
}

/// What a new project starts as. `source` absent reads as [`CreateProjectSource::Empty`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "source", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum CreateProjectSource {
    Empty {
        name: String,
    },
    Clone {
        /// Full URL, `git@…`, or `owner/repo`.
        url: String,
        /// Overrides the dest dir.
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Checks out a branch, tag or commit sha after the clone (≤ 250 chars, no leading `-`, no whitespace/control characters; 400
        /// `INVALID_REF` otherwise).
        #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
        ref_: Option<String>,
        /// An automated caller (a workflow's temporary project): the clone is bounded at 10 min and never prompts.
        #[serde(skip_serializing_if = "Option::is_none")]
        unattended: Option<bool>,
    },
    Create {
        owner: String,
        name: String,
        visibility: RepoVisibility,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
}

rt::string_enum! {
    /// The visibility of a repository to create.
    pub enum RepoVisibility { Private = "private", Public = "public" }
}
default_is!(RepoVisibility::Private);

impl<'de> Deserialize<'de> for CreateProjectSource {
    /// A missing string reads as "", which the create-project route refuses with its own message.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            #[serde(default)]
            source: Option<String>,
            #[serde(default)]
            url: Option<String>,
            #[serde(default)]
            name: Option<String>,
            #[serde(rename = "ref", default)]
            ref_: Option<String>,
            #[serde(default)]
            unattended: Option<bool>,
            #[serde(default)]
            owner: Option<String>,
            #[serde(default)]
            visibility: Option<RepoVisibility>,
            #[serde(default)]
            description: Option<String>,
        }
        let body = Fields::deserialize(deserializer)?;
        match body.source.as_deref() {
            None | Some("empty") => Ok(CreateProjectSource::Empty { name: body.name.unwrap_or_default() }),
            Some("clone") => Ok(CreateProjectSource::Clone {
                url: body.url.unwrap_or_default(),
                name: body.name,
                ref_: body.ref_,
                unattended: body.unattended,
            }),
            Some("create") => Ok(CreateProjectSource::Create {
                owner: body.owner.unwrap_or_default(),
                name: body.name.unwrap_or_default(),
                visibility: body.visibility.unwrap_or_default(),
                description: body.description,
            }),
            Some(other) => Err(serde::de::Error::unknown_variant(other, &["empty", "clone", "create"])),
        }
    }
}

rt::string_enum! {
    /// [`FsEntry::kind`].
    pub enum FsEntryKind { Dir = "dir", File = "file" }
}
default_is!(FsEntryKind::Dir);

/// A filesystem entry returned by the file browser.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsEntry {
    pub name: String,
    pub path: String,
    pub kind: FsEntryKind,
    #[serde(with = "rt::serde_ext::int")]
    pub size: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsListResponse {
    pub path: String,
    /// Parent directory, or null at the filesystem root.
    pub parent: Option<String>,
    pub entries: Vec<FsEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsReadResponse {
    pub path: String,
    pub content: String,
    #[serde(with = "rt::serde_ext::int")]
    pub size: i64,
    /// True when the file was larger than the read cap and content is partial.
    pub truncated: bool,
}

/// One project file returned by GET /api/fs/files (recursive listing for search/quick-open). Gitignored files are left out
/// unless the request sets `includeIgnored=1`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsProjectFile {
    /// Path relative to the searched root, using forward slashes.
    pub path: String,
    #[serde(with = "rt::serde_ext::int")]
    pub size: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsFilesResponse {
    /// Absolute path of the searched root.
    pub root: String,
    pub files: Vec<FsProjectFile>,
    /// True when the listing was capped (more files exist than returned).
    pub truncated: bool,
}

/// One match within a file (from GET /api/fs/search).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsSearchMatch {
    /// 1-based line number.
    #[serde(with = "rt::serde_ext::int")]
    pub line: i64,
    /// The matched line, trimmed and capped to ~300 chars.
    pub text: String,
    /// Match start char offset within `text`.
    #[serde(with = "rt::serde_ext::int")]
    pub start: i64,
    /// Match end char offset within `text`.
    #[serde(with = "rt::serde_ext::int")]
    pub end: i64,
    /// 0-based char offset of the match start within the FULL original line (for editor jumps).
    #[serde(with = "rt::serde_ext::int")]
    pub column: i64,
    /// Length of the match in chars.
    #[serde(with = "rt::serde_ext::int")]
    pub match_length: i64,
}

/// Parameters for GET /api/fs/search. Omitting every optional field reproduces the pre-existing literal, case-insensitive,
/// unfiltered search behavior.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsSearchRequest {
    /// Absolute path of the root to search under.
    pub path: String,
    /// The query text (literal, unless `regex` is set).
    pub q: String,
    /// Match case exactly. Defaults to case-insensitive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case_sensitive: Option<bool>,
    /// Require word boundaries around each match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whole_word: Option<bool>,
    /// Treat `q` as a regular expression (rg-backed only; rejected without ripgrep).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regex: Option<bool>,
    /// Comma-separated glob field limiting which files are searched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<String>,
    /// Comma-separated glob field excluding files from the search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<String>,
    /// Cap on total matches returned.
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub max_results: Option<i64>,
    /// Search gitignored files too (`includeIgnored=1`). Defaults to hiding them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_ignored: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsSearchFileResult {
    /// Path relative to the searched root, using forward slashes.
    pub path: String,
    #[serde(with = "rt::serde_ext::int")]
    pub size: i64,
    pub matches: Vec<FsSearchMatch>,
    /// True when this file had more matches than returned.
    pub truncated: bool,
}

rt::string_enum! {
    /// [`FsSearchResponse::tool`].
    pub enum FsSearchTool { Rg = "rg", Node = "node" }
}
default_is!(FsSearchTool::Rg);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsSearchResponse {
    pub files: Vec<FsSearchFileResult>,
    #[serde(with = "rt::serde_ext::int")]
    pub total_matches: i64,
    /// True when the overall result limit was reached.
    pub limit_hit: bool,
    /// Tool used to search (diagnostics).
    pub tool: FsSearchTool,
}

/// One entry inside an archive (from GET /api/fs/archive).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArchiveEntry {
    /// POSIX-separated path within the archive, e.g. "src/index.ts".
    pub name: String,
    #[serde(with = "rt::serde_ext::int")]
    pub size: i64,
    pub dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsArchiveResponse {
    /// False when no host tool can read this archive format.
    pub supported: bool,
    pub entries: Vec<ArchiveEntry>,
    /// True when the listing was capped (more entries exist than returned).
    pub truncated: bool,
    /// Tool used (diagnostics), e.g. "7z" | "bsdtar".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Why unsupported, when supported is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One column of a parquet file (from GET /api/fs/parquet).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ParquetColumn {
    pub name: String,
    /// Human-readable type label, e.g. "INT64" | "STRING" | "TIMESTAMP" | "LIST".
    pub r#type: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsParquetResponse {
    /// False when the file can't be parsed (corrupt, exotic codec).
    pub supported: bool,
    /// Total rows in the file (not the window).
    #[serde(with = "rt::serde_ext::int")]
    pub row_count: i64,
    pub columns: Vec<ParquetColumn>,
    /// Window of rows, positional per `columns`. Values are JSON-safe.
    pub rows: Vec<Vec<Value>>,
    /// Echo of the effective (clamped) window offset.
    #[serde(with = "rt::serde_ext::int")]
    pub offset: i64,
    /// Why unsupported, when supported is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsCreateRequest {
    pub path: String,
    pub kind: FsEntryKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsRenameRequest {
    /// Absolute path (under fsRoot) of the entry to rename.
    pub path: String,
    /// New basename: a single segment, no separators. The parent dir is unchanged.
    pub new_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsWriteRequest {
    pub path: String,
    pub content: String,
}

/// Largest single file accepted by `POST /api/fs/upload` and `POST /api/sessions/:id/upload`. Shared so the clients'
/// pre-flight skip and the daemon's 413 agree. Both routes take the file as a RAW `application/octet-stream` body (metadata
/// in the query string) that the daemon streams to disk, so this is a disk-space/UX guard, not a runtime limit: it can be
/// raised freely. (It must NOT go back to base64-in-JSON: that buffers the body into one V8 string, capped at ~512 MiB, on
/// both ends.)
pub const MAX_UPLOAD_BYTES: i64 = 500 * 1024 * 1024;

/// What a client may hand an upload method as the file bytes.
/// TS `Blob | ArrayBuffer | Uint8Array`; a stream goes on the wire as it comes.
pub type UploadData = BodyInit;

rt::string_enum! {
    /// [`FsUploadRequest::on_conflict`].
    pub enum FsUploadConflictPolicy { Error = "error", Overwrite = "overwrite", Rename = "rename" }
}
default_is!(FsUploadConflictPolicy::Error);

/// Query parameters of `POST /api/fs/upload`. The request body is the raw file bytes (`Content-Type:
/// application/octet-stream`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsUploadRequest {
    /// Absolute directory under fsRoot the upload lands in.
    pub dest_dir: String,
    /// Path within the upload, POSIX-separated, e.g. "folder 1/folder 2/file_c.txt".
    pub relative_path: String,
    /// Conflict policy when the target already exists. Default "error".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<FsUploadConflictPolicy>,
}

rt::string_enum! {
    /// [`FsUploadResponse::conflict_kind`].
    pub enum FsUploadConflictKind { File = "file", Dir = "dir", Parent = "parent" }
}
default_is!(FsUploadConflictKind::File);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsUploadResponse {
    /// Absolute final path written (after any rename); "" when conflict is true.
    pub path: String,
    /// Final basename actually written (differs from the source under "rename").
    pub name: String,
    /// Bytes written (0 when conflict is true).
    #[serde(with = "rt::serde_ext::int")]
    pub size: i64,
    /// True when the write did NOT happen because the target: or an intermediate path segment: already existed: either
    /// onConflict was "error" and the target existed, OR a file occupies an intermediate directory in destDir or relativePath
    /// (reported for ANY onConflict, since mkdir then fails). In this case path is "" and size is 0; see conflictKind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<bool>,
    /// What already occupied the path (drives the type-clash message): `file` or `dir` at the target itself (another name for
    /// the file can land), `parent` a file where the path needs a folder (no name in that folder can; an older daemon said
    /// `file`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_kind: Option<FsUploadConflictKind>,
}

/// Server-side file-browser capabilities (GET /api/fs/capabilities).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsCapabilitiesResponse {
    /// True when the server can produce a folder zip (a zip tool is on PATH).
    pub folder_zip: bool,
    /// Resolved zip tool basename for diagnostics ("bsdtar"|"zip"|"7z"|…), or null.
    pub zip_tool: Option<String>,
    // boxes: answered only for `?path=` inside a box project (the box's own tools, spec §8.7).
    /// The archive-listing tool the box has ("7z"|"bsdtar"|…), or null.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub archive_tool: Option<Option<String>>,
    /// Whether regex search works (ripgrep is in the box).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regex_search: Option<bool>,
}

rt::string_enum! {
    // Git: a project's git repo surfaced as a GitHub-Desktop-style tab. Stateless; the daemon shells out to `git` in the project
    // dir (no PTY/session).

    pub enum GitFileStatus {
        Modified = "modified",
        Added = "added",
        Deleted = "deleted",
        Renamed = "renamed",
        Copied = "copied",
        Typechange = "typechange",
        Untracked = "untracked",
        Conflicted = "conflicted",
    }
}
default_is!(GitFileStatus::Modified);

/// A changed file in the working tree / index. A file may be both staged and unstaged.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitFileChange {
    pub path: String,
    pub status: GitFileStatus,
    /// Present in the index (will be committed).
    pub staged: bool,
    /// Has working-tree changes not yet staged.
    pub unstaged: bool,
    /// Original path for renames/copies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitStatusResponse {
    pub is_repo: bool,
    /// Current branch name; null when detached or no commits yet.
    pub branch: Option<String>,
    pub detached: bool,
    /// Upstream ref, e.g. "origin/main"; null when none.
    pub upstream: Option<String>,
    #[serde(with = "rt::serde_ext::int")]
    pub ahead: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub behind: i64,
    /// ISO timestamp from .git/FETCH_HEAD mtime, or null if never fetched.
    pub last_fetched: Option<String>,
    pub files: Vec<GitFileChange>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitDiffResponse {
    /// Raw unified diff text (git diff / git show output, --no-color). Empty when no diff.
    pub diff: String,
    pub binary: bool,
}

/// `GET /api/git/working-diff?path=&maxBytes=`: the project's uncommitted changes as ONE patch (a saved prompt's `{diff}`).
/// `isRepo:false`: never an error: for a non-repo, like `/api/git/status`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitWorkingDiffResponse {
    pub is_repo: bool,
    /// Staged and unstaged changes against HEAD (`git diff HEAD`; against the empty tree before the first commit),
    /// `--no-color --no-ext-diff`, cut at a line boundary within `maxBytes`. `""` when the tree is clean.
    pub diff: String,
    /// True when `diff` was cut.
    pub truncated: bool,
    /// Untracked, non-ignored files: not in the patch: repo-relative.
    pub untracked: Vec<String>,
}

/// `maxBytes` when the query names none.
pub const GIT_WORKING_DIFF_DEFAULT_MAX_BYTES: i64 = 64 * 1024;

/// `maxBytes` is clamped to `[1, GIT_WORKING_DIFF_MAX_BYTES]`.
pub const GIT_WORKING_DIFF_MAX_BYTES: i64 = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitLogEntry {
    pub sha: String,
    pub short_sha: String,
    /// Parent SHAs (empty for a root commit, >1 for a merge). Drives the commit graph.
    pub parents: Vec<String>,
    pub subject: String,
    pub body: String,
    pub author_name: String,
    pub author_email: String,
    /// ISO author date.
    pub date: String,
    /// Decorations: branch/tag names on this commit, e.g. ["main", "origin/main", "v1.2"].
    pub refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitCommitFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: GitFileStatus,
    #[serde(with = "rt::serde_ext::int")]
    pub additions: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub deletions: i64,
    pub binary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitCommitDetail {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
    pub body: String,
    pub author_name: String,
    pub author_email: String,
    pub date: String,
    pub files: Vec<GitCommitFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitBranch {
    pub name: String,
    pub current: bool,
    /// Commits this branch has that its upstream doesn't (0 when no upstream).
    #[serde(with = "rt::serde_ext::int")]
    pub ahead: i64,
    /// Commits its upstream has that this branch doesn't (0 when no upstream).
    #[serde(with = "rt::serde_ext::int")]
    pub behind: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitBranchesResponse {
    pub current: Option<String>,
    pub local: Vec<GitBranch>,
    /// Remote-tracking branch names, e.g. ["origin/main", "origin/dev"].
    pub remote: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitCommitRequest {
    pub path: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Generic result for git mutations (stage/unstage/commit/discard/fetch/pull/push/checkout).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitOpResult {
    pub ok: bool,
    /// Combined stdout/stderr of the op (shown for fetch/pull/push), trimmed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// One entry of `git stash list`. `index` is the position in that list, which is also the only handle the API accepts: every
/// stash mutation takes an index and the daemon builds the `stash@{n}` ref itself (a client never names a raw ref).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitStashEntry {
    #[serde(with = "rt::serde_ext::int")]
    pub index: i64,
    /// Full SHA of the stash commit.
    pub sha: String,
    /// Branch the stash was taken on ("" when git's subject didn't name one).
    pub branch: String,
    /// The stash message ("WIP on …" reduced to its tail, or the custom -m text).
    pub message: String,
    /// ISO author date of the stash commit.
    pub date: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitStashCreateRequest {
    pub path: String,
    /// Custom stash message; omitted/blank → git's own "WIP on <branch>: …".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Also stash untracked files (`git stash push -u`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_untracked: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitStashActionRequest {
    pub path: String,
    /// Position in `git stash list`: resolved to `stash@{index}` server-side.
    #[serde(with = "rt::serde_ext::int")]
    pub index: i64,
    /// The `sha` this client saw at that position. Required: the list can shift under a client (another client or a terminal
    /// stashing/dropping), and an index-only Drop would then destroy a different, unrecoverable stash. The daemon re-resolves
    /// `stash@{index}` and answers 409 unless it still is `sha`.
    pub sha: String,
}

/// Payload of the "project.git.changed" event (channel "projects"), pushed by the daemon's scoped git watcher while at least
/// one `/events?project=<path>` client is subscribed to that project. Carries the fresh status so a subscriber can apply it
/// without a follow-up read.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitStatusChangedPayload {
    /// The watched project directory (the daemon's resolved path).
    pub path: String,
    pub status: GitStatusResponse,
}

rt::string_enum! {
    // To-do lists: daemon-owned, synced checklists. One record per list; the checklist is GitHub task-list markdown in `body`.
    // Scoped to a workspace (refKey = workspace name) or a project (refKey = project path). No PTY/session.

    pub enum TodoScope { Workspace = "workspace", Project = "project" }
}
default_is!(TodoScope::Workspace);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TodoListRecord {
    pub id: String,
    /// free-form, renamable (NOT a filename)
    pub name: String,
    pub scope: TodoScope,
    /// workspace name (scope "workspace") | project path (scope "project")
    pub ref_key: String,
    /// "- [ ] a\n- [x] b" ; "" when empty
    pub body: String,
    /// ISO
    pub created_at: String,
    /// ISO (TodoListRecord timestamp)
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTodoRequest {
    pub scope: TodoScope,
    pub ref_key: String,
    /// default "Untitled"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Patch: send only the fields you change.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateTodoRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// `POST /api/todos/:id/toggle`: check or uncheck ONE task item of a list, atomically.
pub fn todo_toggle_route(id: &str) -> String {
    format!("/api/todos/{}/toggle", rt::uri::encode_uri_component(id))
}

/// `POST /api/todos/:id/toggle` body. The daemon edits that item's mark in the STORED body in one step (no other write can
/// land between its read and its write), so a toggle never overwrites a concurrent edit. `item`: the item's 1-based index
/// among the list's task items, or its exact text (trimmed, case-insensitive). `checked`: the state to set; omitted flips it.
/// Setting the state it already has writes nothing. Refusals: 404 (no such list), 400 (no such / an ambiguous item), `{code:
/// "TODO_ERROR", message}` like the other todo routes.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToggleTodoItemRequest {
    pub item: TodoItemRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
}

/// `POST /api/todos/:id/toggle` answer: the item as matched, its state now, the list's whole body now.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToggleTodoItemResponse {
    pub id: String,
    pub item: String,
    pub checked: bool,
    pub body: String,
}

/// `/events` channel "todos"; type one of these. Payload is always a full TodoListRecord (for "todo.deleted" it is the record
/// as it was at deletion: clients remove by id).
rt::string_enum! {
    pub enum TodoEventType { Created = "todo.created", Updated = "todo.updated", Deleted = "todo.deleted" }
}

/// One quota window (0–100 % used) with its reset time (ISO 8601).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageWindow {
    pub percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// Optional capacity fields when a multi-account source provides them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    /// The window's full length in minutes, when the provider states it (pace markers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<f64>,
}

/// A model-scoped quota window (e.g. the Fable weekly cap on Max plans), labeled with the provider's own display name for
/// that scope.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScopedUsageWindow {
    #[serde(flatten)]
    pub window: UsageWindow,
    pub label: String,
}
extends!(ScopedUsageWindow.window: UsageWindow);

/// Per sub-account quota for agents that pool multiple logins.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageAccount {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub available: bool,
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub session: Option<UsageWindow>,
    pub weekly: Option<UsageWindow>,
    /// Model-scoped weekly caps, when the source reports any (Claude: Fable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scoped_windows: Option<Vec<ScopedUsageWindow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// Original successful reading, for display only; never a current quota.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_known: Option<UsageLastKnown>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_reauth: Option<bool>,
}

rt::string_enum! {
    /// [`UsageAggregate::strategy`].
    pub enum UsageAggregateStrategy {
        EqualWeight = "equal-weight",
        CapacityWeighted = "capacity-weighted",
        SourceProvided = "source-provided",
        WorstAccount = "worst-account",
    }
}
default_is!(UsageAggregateStrategy::EqualWeight);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageAggregate {
    pub strategy: UsageAggregateStrategy,
    #[serde(with = "rt::serde_ext::int")]
    pub account_count: i64,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub stale_account_count: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentUsage {
    /// was "claude" | "codex"; opened up so new agents can report usage
    pub id: String,
    /// installed + logged in + at least one window present.
    pub available: bool,
    /// data known but the token/log is expired/old (last-known shown greyed).
    pub stale: bool,
    /// e.g. "Max 20x", "Pro".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// rolling 5-hour window (aggregate when multi-account).
    pub session: Option<UsageWindow>,
    pub weekly: Option<UsageWindow>,
    /// Model-scoped weekly caps, when the source reports any (Claude: Fable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scoped_windows: Option<Vec<ScopedUsageWindow>>,
    /// ISO time the reading was actually obtained (for an honest "as of").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_known: Option<UsageLastKnown>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_reauth: Option<bool>,
    /// Per-account breakdown when the agent pools multiple accounts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<UsageAccount>>,
    /// The System (daemon-home) login's own reading when managed accounts exist. It participates in the worst-account
    /// aggregate, so the panel must be able to show it: otherwise the head numbers can exceed every visible row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<UsageAccount>,
    /// How the top-level session/weekly windows were aggregated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aggregate: Option<UsageAggregate>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageResponse {
    /// Only logged-in agents; empty ⇒ the widget hides. Freshness lives on each agent's `asOf`; there is deliberately no
    /// top-level poll timestamp.
    pub agents: Vec<AgentUsage>,
}

rt::string_enum! {
    pub enum UsageEventType { UsageChanged = "usage.changed" }
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageCostBreakdown {
    pub input: f64,
    pub output: f64,
    pub cache: f64,
}

rt::string_enum! {
    /// [`UsageTokenRow::cost_source`].
    pub enum UsageTokenCostSource { ApiEquivalent = "api_equivalent" }
}
default_is!(UsageTokenCostSource::ApiEquivalent);

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageTokenRow {
    pub agent: String,
    pub model: String,
    pub day: String,
    #[serde(with = "rt::serde_ext::int")]
    pub input_tokens: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub output_tokens: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub cache_read_tokens: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub cache_write_tokens: i64,
    /// 1h-TTL subset of cacheWriteTokens (bills at 2x input instead of 1.25x). Optional: absent in cache files persisted
    /// before this field existed.
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub cache_write1h_tokens: Option<i64>,
    pub cost_usd: Option<f64>,
    /// Written before the breakdown, as the scanner builds a row.
    pub cost_source: UsageTokenCostSource,
    /// Per-class share of costUsd (cache = reads + writes). Optional: absent in cache files persisted before this field
    /// existed; null for unpriced models.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cost_breakdown: Option<Option<UsageCostBreakdown>>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageTokensResponse {
    pub rows: Vec<UsageTokenRow>,
    pub as_of: String,
}

/// `GET /api/usage/chat-threads?agent=<adapter>`: what one agent's Orquester agent-chat threads recorded per settled turn:
/// the provider-REPORTED cost and tokens: summed per UTC day and model, read from the threads' own event logs (closed chats
/// included). Only Orquester's chats: the agent's use outside Orquester is not in it (`scope`). For agents with no transcript
/// scanner (Grok); additive: an older daemon answers 404.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatThreadUsageRow {
    pub day: String,
    pub model: String,
    /// Settled turns counted.
    #[serde(with = "rt::serde_ext::int")]
    pub turns: i64,
    /// Turns whose provider reported a cost (the rest add tokens only).
    #[serde(with = "rt::serde_ext::int")]
    pub costed_turns: i64,
    /// Input tokens, cached ones included (the adapters' convention).
    #[serde(with = "rt::serde_ext::int")]
    pub input_tokens: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub output_tokens: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub cached_input_tokens: i64,
    /// The sum of the reported costs; null when no turn of the row reported one.
    pub cost_usd: Option<f64>,
}

rt::string_enum! {
    /// [`ChatThreadUsageResponse::scope`].
    pub enum ChatThreadUsageScope { OrquesterChats = "orquester-chats" }
}
default_is!(ChatThreadUsageScope::OrquesterChats);

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatThreadUsageResponse {
    pub agent: String,
    pub scope: ChatThreadUsageScope,
    pub rows: Vec<ChatThreadUsageRow>,
    pub as_of: String,
    /// Log lines too long to read (over 4 MiB) that were skipped; absent when none.
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub skipped_lines: Option<i64>,
}

rt::string_enum! {
    // Usage history (the Usage view) `GET /api/usage/history?range=24h|<N>d&tz=<IANA>[&refresh=1]`: token use and its
    // API-equivalent cost from the daemon's hourly ledger, grouped into periods (local days, or UTC hours for 24h). Additive: an
    // older daemon answers 404.

    /// A request's service tier: Claude fast mode and Codex priority are `fast`.
    pub enum UsageSpeed { Standard = "standard", Fast = "fast", Ultrafast = "ultrafast" }
}
default_is!(UsageSpeed::Standard);

/// USD per 1,000,000 tokens. Omitted cache rates fall back (see the pricing module).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageModelRates {
    pub input: f64,
    pub output: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write5m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write1h: Option<f64>,
}

/// Token sums. `input` is uncached input; `cacheWrite` includes its `cacheWrite1h` subset; `output` includes `reasoning`.
/// Processed = input + cacheRead + cacheWrite + output.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageTokenTotals {
    #[serde(with = "rt::serde_ext::int")]
    pub input: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub cache_read: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub cache_write: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub cache_write1h: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub output: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub reasoning: i64,
}

/// USD split of an estimated cost.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageCostParts {
    pub input: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
}

rt::string_enum! {
    /// `estimated`: priced from tokens (built-in or user rates); `reported`: the provider's own per-turn cost; `unpriced`: no
    /// known price: unknown, not zero.
    pub enum UsageCostSource { Estimated = "estimated", Reported = "reported", Unpriced = "unpriced" }
}
default_is!(UsageCostSource::Estimated);

/// One (period, agent, model, speed) cell. `model` is after the user's "map to" aliases.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageHistoryBucket {
    /// Index into [`UsageHistoryResponse::periods`].
    #[serde(with = "rt::serde_ext::int")]
    pub period: i64,
    pub agent: String,
    pub model: String,
    pub speed: UsageSpeed,
    pub tokens: UsageTokenTotals,
    #[serde(with = "rt::serde_ext::int")]
    pub requests: i64,
    /// Null when no part of the cell has a price.
    pub cost_usd: Option<f64>,
    /// Split of an estimated cost; null for reported or unpriced cells.
    pub cost: Option<UsageCostParts>,
    pub cost_source: UsageCostSource,
    /// cacheRead × (input rate − cache-read rate); 0 when unpriced or reported.
    pub cache_savings_usd: f64,
    /// Processed tokens with no price (excluded from cost).
    pub unpriced_tokens: f64,
    /// For an estimated fast/ultrafast cell: what the same tokens cost at standard rates (the premium is costUsd −
    /// standardCostUsd). Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standard_cost_usd: Option<f64>,
}

/// One (project, agent, model) over the whole range. `project` is "<workspace>/<project>", or "" for use outside the
/// workspaces root.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageHistoryProjectBucket {
    pub project: String,
    pub agent: String,
    pub model: String,
    pub tokens: UsageTokenTotals,
    #[serde(with = "rt::serde_ext::int")]
    pub requests: i64,
    pub cost_usd: Option<f64>,
    pub unpriced_tokens: f64,
}

/// Distinct sessions active in the range (a session spanning days counts once).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageHistorySessions {
    #[serde(with = "rt::serde_ext::int")]
    pub total: i64,
    pub by_agent: IndexMap<String, i64>,
    /// Keyed `${agent}:${model}`.
    pub by_model: IndexMap<String, i64>,
    /// Keyed by project ("" = outside the workspaces root).
    pub by_project: IndexMap<String, i64>,
    /// Keyed `${agent}:${project}`: a session belongs to one agent, so summing the visible agents' entries of a project is
    /// exact when some agents are filtered out.
    pub by_project_agent: IndexMap<String, i64>,
}

rt::string_enum! {
    /// [`UsageHistorySource::scope`].
    pub enum UsageHistoryScope { Transcripts = "transcripts", OrquesterChats = "orquester-chats" }
}
default_is!(UsageHistoryScope::Transcripts);

/// Where an agent's usage comes from and how far back it reaches.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageHistorySource {
    pub agent: String,
    /// `orquester-chats`: only chats run in Orquester (Grok, OpenCode).
    pub scope: UsageHistoryScope,
    /// Oldest recorded hour for this agent (ISO), or null when none.
    pub oldest_at: Option<String>,
}

rt::string_enum! {
    /// [`UsageHistoryResponse::resolution`].
    pub enum UsageHistoryResolution { Hour = "hour", Day = "day" }
}
default_is!(UsageHistoryResolution::Hour);

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageHistoryResponse {
    /// As requested: "24h" or "<N>d" (1 ≤ N ≤ 90).
    pub range: String,
    pub resolution: UsageHistoryResolution,
    /// The zone periods were cut in (UTC when the requested zone was invalid).
    pub time_zone: String,
    /// Window bounds, ISO instants: inclusive start, exclusive end.
    pub since: String,
    pub until: String,
    /// Oldest first: "YYYY-MM-DD" days, or ISO hour starts. Zero-activity periods included.
    pub periods: Vec<String>,
    pub buckets: Vec<UsageHistoryBucket>,
    pub project_buckets: Vec<UsageHistoryProjectBucket>,
    pub sessions: UsageHistorySessions,
    pub sources: Vec<UsageHistorySource>,
    /// When this daemon started keeping its usage ledger (ISO), or null before the first write.
    pub recorded_since: Option<String>,
    /// The first transcript scan since the daemon started is still running: totals may grow.
    pub scanning: bool,
    pub as_of: String,
    pub cost_source: UsageTokenCostSource,
}

rt::string_enum! {
    /// [`UsagePriceModelInfo::status`].
    pub enum UsagePriceStatus {
        Override = "override",
        Alias = "alias",
        Builtin = "builtin",
        Reported = "reported",
        Unpriced = "unpriced",
    }
}
default_is!(UsagePriceStatus::Override);

/// `GET/PUT /api/usage/prices`: the connected daemon's model prices.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsagePriceModelInfo {
    pub agent: String,
    pub model: String,
    pub status: UsagePriceStatus,
    /// The built-in table key the model resolves to, or null.
    pub pricing_key: Option<String>,
    /// The model this one is counted as ("map to"), or null.
    pub alias_of: Option<String>,
    /// Processed tokens over the last 90 days.
    #[serde(with = "rt::serde_ext::int")]
    pub tokens: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageBuiltinPrice {
    pub model: String,
    pub rates: UsageModelRates,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fast: Option<UsageModelRates>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ultrafast: Option<UsageModelRates>,
}

rt::string_enum! {
    /// [`UsagePricesResponse::currency`].
    pub enum UsagePriceCurrency { Usd = "USD" }
}
default_is!(UsagePriceCurrency::Usd);

rt::string_enum! {
    /// [`UsagePricesResponse::unit`].
    pub enum UsagePriceUnit { PerMillionTokens = "per_million_tokens" }
}
default_is!(UsagePriceUnit::PerMillionTokens);

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsagePricesResponse {
    pub currency: UsagePriceCurrency,
    pub unit: UsagePriceUnit,
    pub builtin: Vec<UsageBuiltinPrice>,
    pub overrides: IndexMap<String, UsageModelRates>,
    pub aliases: IndexMap<String, String>,
    /// Every model in the ledger's last 90 days, processed tokens desc.
    pub seen_models: Vec<UsagePriceModelInfo>,
}

/// Only the models named change; `null` removes an override or mapping.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsagePricesPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overrides: Option<IndexMap<String, Option<UsageModelRates>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aliases: Option<IndexMap<String, Option<String>>>,
}

rt::string_enum! {
    /// [`SubagentCacheTtlCheck::outcome`].
    pub enum SubagentCacheTtlOutcome {
        OneHour = "1h",
        FiveMinutes = "5m",
        Hold = "hold",
        Insufficient = "insufficient",
    }
}
default_is!(SubagentCacheTtlOutcome::OneHour);

/// One auto-mode check of the Claude subagent prompt-cache lifetime.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubagentCacheTtlCheck {
    pub at: String,
    /// `hold`: within the margin, the previous choice stayed. `insufficient`: too few requests to judge.
    pub outcome: SubagentCacheTtlOutcome,
    /// Subagent requests looked at, over the trailing `windowDays`.
    #[serde(with = "rt::serde_ext::int")]
    pub requests: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub window_days: i64,
    /// Estimated cache cost of 1h relative to 5m, in percent; null when not judged.
    pub change_pct: Option<f64>,
}

rt::string_enum! {
    /// [`SubagentCacheTtlStatus::mode`].
    pub enum SubagentCacheTtlMode { Auto = "auto", OneHour = "1h", FiveMinutes = "5m" }
}
default_is!(SubagentCacheTtlMode::Auto);

rt::string_enum! {
    /// [`SubagentCacheTtlStatus::ttl`].
    pub enum SubagentCacheTtl { OneHour = "1h", FiveMinutes = "5m" }
}
default_is!(SubagentCacheTtl::OneHour);

/// `GET /api/usage/subagent-cache-ttl`: the `claudeSubagentCacheTtl` pref as it applies right now.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubagentCacheTtlStatus {
    pub mode: SubagentCacheTtlMode,
    /// What the next Claude launch gets.
    pub ttl: SubagentCacheTtl,
    /// Auto's last check; null before the first one.
    pub last_check: Option<SubagentCacheTtlCheck>,
    /// When auto checks again; null in a fixed mode or before the first check.
    pub next_check_at: Option<String>,
}

// Web Push: the PWA subscribes browsers to attention pushes that fire when an agent session rings the terminal bell. The
// daemon owns a VAPID keypair; only the public key ever crosses the wire (the private key stays in push.json).

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PushInfoResponse {
    pub supported: bool,
    pub vapid_public_key: String,
    #[serde(with = "rt::serde_ext::int")]
    pub subscription_count: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PushSubscriptionKeys {
    pub p256dh: String,
    pub auth: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PushSubscribeRequest {
    pub endpoint: String,
    pub keys: PushSubscriptionKeys,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PushUnsubscribeRequest {
    pub endpoint: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PushTestResponse {
    #[serde(with = "rt::serde_ext::int")]
    pub sent: i64,
}

/// `notify_user` caps (unified MCP design 2026-10-15 §4.1).
pub const PUSH_NOTIFY_TITLE_MAX_CHARS: usize = 120;

pub const PUSH_NOTIFY_BODY_MAX_CHARS: usize = 300;

/// `POST /api/push/notify`: an agent's Web Push to the user's devices (`notify_user`), deep-linked to `sessionId` (payload
/// `tag: session-<id>`) when given. Rate-limited by the daemon (1 per chat per 5 min; 1 per external credential per minute →
/// 429). No push carries an action button.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PushNotifyRequest {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// The chat to open on click; also the push's tag (`session-<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// `sent`: devices the push reached (0 when push is unsupported or nobody subscribed).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PushNotifyResponse {
    #[serde(with = "rt::serde_ext::int")]
    pub sent: i64,
}

/// Every push the daemon sends to Web Push subscribers is also published on the event bus (channel [`PUSH_CHANNEL`], type
/// [`PUSH_NOTIFICATION_EVENT_TYPE`]), after the same debounce and rate limits, so a client that notifies on its own (the
/// desktop app) shows exactly what a phone would.
pub const PUSH_CHANNEL: &str = "push";

pub const PUSH_NOTIFICATION_EVENT_TYPE: &str = "push.notification";

rt::string_enum! {
    /// Which push it is: a terminal bell, a structural agent state, an approval card, `notify_user`, or a workflow run.
    pub enum PushNotificationKind {
        Attention = "attention",
        NeedsInput = "needs-input",
        Finished = "finished",
        PlanReady = "plan-ready",
        Approval = "approval",
        Agent = "agent",
        Workflow = "workflow",
    }
}
default_is!(PushNotificationKind::Attention);

/// Payload of `push.notification`: the Web Push payload's text and deep link, plus its kind.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PushNotificationEvent {
    pub kind: PushNotificationKind,
    pub title: String,
    pub body: String,
    /// Replaces an earlier notification with the same tag (`session-<id>`, `workflow-<id>`, `orquester-agent`).
    pub tag: String,
    /// The session to open on click.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The workflow run to open on click (`kind: "workflow"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// A gate waiting for the person (`kind: "workflow"`, spec 2026-11-10 §6.4): the run opens with this gate selected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate_id: Option<String>,
}

// Daemon-pointing MCP servers (unified MCP design 2026-10-15 §12.1): MCP servers in an agent CLI's config that reach THIS
// daemon's full-trust `/mcp`: denied inside every Orquester chat.

/// `GET [?projectPath=<abs>[&cwd=<abs>]]` → [`DaemonMcpServersResponse`]. Both transports, bearer on HTTP. Without
/// `projectPath`: every project's configs (the panel's view); with it, that project's: and with `cwd` (a directory inside
/// it), every directory's from the project down to `cwd` (what a chat started there loads). Each project-scope server names
/// the directory whose config holds it as its `projectPath`.
pub const AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE: &str = "/api/agent-profile/daemon-mcp-servers";

rt::string_enum! {
    /// Why a server is flagged: its headers carry a bearer this daemon accepts (`bearer`), its URL resolves to this daemon's
    /// `/mcp` (`url`), or it is named `orquester` without being Orquester's own (`name`).
    pub enum DaemonPointingReason { Bearer = "bearer", Url = "url", Name = "name" }
}
default_is!(DaemonPointingReason::Bearer);

rt::string_enum! {
    /// [`DaemonPointingServer::scope`].
    pub enum DaemonPointingScope { User = "user", Project = "project" }
}
default_is!(DaemonPointingScope::User);

/// One flagged server. Never its bearer, headers or env values.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DaemonPointingServer {
    pub agent: AgentProfileAgentId,
    /// The account home whose config holds it: `"system"` or a managed account id.
    pub home: String,
    /// `user`: the CLI's user config in that home; `project`: a project-level config.
    pub scope: DaemonPointingScope,
    /// `scope: "project"`: the project (or, for a `cwd` read, the directory inside it) whose config holds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    /// The server's name as the CLI knows it (what a deny rule names).
    pub name: String,
    pub reason: DaemonPointingReason,
    /// `true` when EVERY home of `agent` loads it, whatever `home` says. Grok inherits the user's system `~/.claude.json`
    /// servers, and a managed Grok account sets only `GROK_HOME`, so those servers are reported under `grok` with this flag
    /// and must be denied in every Grok chat. Absent: only `home` loads it. Additive: an older reader ignores it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all_homes: Option<bool>,
    /// A Codex project-level server: the Codex homes (`"system"` or account ids) that load it: Codex reads a project's
    /// `.codex/config.toml` only where that home trusts the directory. Absent: every home of `agent` loads it. Display only:
    /// chats deny it in every home (a denial of a server Codex did not load is harmless). Additive: an older reader ignores
    /// it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loaded_by_homes: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DaemonMcpServersResponse {
    pub servers: Vec<DaemonPointingServer>,
}

/// Public auth metadata for the HTTP transport (no secrets). Sign in at `authRoutes.login`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AuthInfoResponse {
    pub auth_required: bool,
    /// Whether the credential also needs a username (UI hint; shows the username field). True when auth is required. The
    /// username itself is never returned.
    pub requires_username: bool,
}

rt::string_enum! {
    // Registry: shells & agents share the same shape.

    /// `"agent-chat"` is a SESSION kind, never a catalog kind: no `REGISTRY` entry carries it. An agent-chat tab still names an
    /// agent entry through `refId`, and that entry's `chat.adapter` (see `@orquester/registry`) picks the adapter. Agent chat
    /// design spec §5.2/§5.3, §7.1.
    pub enum RegistryKind {
        Shell = "shell",
        Agent = "agent",
        AgentChat = "agent-chat",
        Ide = "ide",
        FileExplorer = "file-explorer",
        Browser = "browser",
    }
}
default_is!(RegistryKind::Shell);

/// Kinds that own a persistent session (a PTY, or an agent-host thread).
rt::string_enum! {
    pub enum SessionKind { Shell = "shell", Agent = "agent", AgentChat = "agent-chat" }
}
impl From<SessionKind> for RegistryKind {
    fn from(kind: SessionKind) -> Self {
        match kind {
            SessionKind::Shell => RegistryKind::Shell,
            SessionKind::Agent => RegistryKind::Agent,
            SessionKind::AgentChat => RegistryKind::AgentChat,
        }
    }
}

/// Kinds whose session is a real PTY the terminal surfaces can attach to.
rt::string_enum! {
    pub enum PtySessionKind { Shell = "shell", Agent = "agent" }
}
impl From<PtySessionKind> for RegistryKind {
    fn from(kind: PtySessionKind) -> Self {
        match kind {
            PtySessionKind::Shell => RegistryKind::Shell,
            PtySessionKind::Agent => RegistryKind::Agent,
        }
    }
}

/// Kinds the "Open in…" menu can launch (fire-and-forget, with a path).
rt::string_enum! {
    pub enum OpenKind { Ide = "ide", FileExplorer = "file-explorer", Browser = "browser" }
}
impl From<OpenKind> for RegistryKind {
    fn from(kind: OpenKind) -> Self {
        match kind {
            OpenKind::Ide => RegistryKind::Ide,
            OpenKind::FileExplorer => RegistryKind::FileExplorer,
            OpenKind::Browser => RegistryKind::Browser,
        }
    }
}

rt::string_enum! {
    /// Lifecycle of a daemon-managed install/update for an agent.
    pub enum RegistryInstallState { Idle = "idle", Installing = "installing", Error = "error" }
}
default_is!(RegistryInstallState::Idle);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryEntryChat {
    pub adapter: AgentAdapterId,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RegistryEntry {
    pub id: String,
    pub name: String,
    pub kind: RegistryKind,
    /// Candidate binaries (names and/or absolute install paths); first found wins (cached).
    pub bin: Vec<String>,
    /// Extra args passed to the resolved bin when a session is launched (e.g. ["--d"]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Launch the resolved bin as a child of a real shell instead of execing it directly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch_via_shell: Option<bool>,
    /// Extra environment variables set on the session process when launched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, String>>,
    /// Absolute path of the resolved bin, when found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_bin: Option<String>,
    /// True only when a candidate bin resolved.
    pub enabled: bool,
    /// Flag to print a version (agents only), e.g. "--version".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_flag: Option<String>,
    /// Shell command to install the bin (agents only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_cmd: Option<String>,
    /// Shell command to update the bin (agents only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_cmd: Option<String>,
    /// Live install/update status (daemon-managed, streamed over events).
    pub install_state: RegistryInstallState,
    /// Agent-chat adapter this entry opens a chat tab with (chat design spec §5.3), mirrored from the static catalog. **An
    /// agent row without `chat` cannot open a chat tab**: that is the whole gate the launch flow reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<RegistryEntryChat>,
    /// Installed version, detected by running the version flag at startup (cached).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Captured output when `installState === "error"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RegistryResponse {
    pub shells: Vec<RegistryEntry>,
    pub agents: Vec<RegistryEntry>,
    pub ides: Vec<RegistryEntry>,
    pub file_explorers: Vec<RegistryEntry>,
    pub browsers: Vec<RegistryEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RegistryActionResult {
    pub ok: bool,
    #[serde(with = "rt::serde_ext::int")]
    pub exit_code: i64,
    pub output: String,
}

// Project scaffold templates: a static catalog whose commands the CLIENT types into a fresh terminal tab (never executed
// daemon-side), plus per-host availability the daemon computes by probing `requires` against PATH.

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectTemplateOptionSummary {
    pub id: String,
    pub label: String,
    /// Appended when on. Empty string = append nothing (the CLI's own default).
    pub flag_on: String,
    /// Appended when off. Empty string = append nothing.
    pub flag_off: String,
    pub default_on: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectTemplateVariantSummary {
    pub id: String,
    pub name: String,
    /// Opaque icon id; the client owns the id → mark mapping.
    pub icon: String,
    /// Base command, before the option flags are appended.
    pub command: String,
    pub options: Vec<ProjectTemplateOptionSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectTemplateSummary {
    pub id: String,
    pub name: String,
    pub category: String,
    pub icon: String,
    /// Bins this template needs on the daemon host's PATH.
    pub requires: Vec<String>,
    pub variants: Vec<ProjectTemplateVariantSummary>,
    /// True when every `requires` bin resolved on the daemon host.
    pub available: bool,
    /// The subset of `requires` that did not resolve (named in the UI's disabled hint).
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectTemplatesResponse {
    pub templates: Vec<ProjectTemplateSummary>,
}

/// One past conversation of one agent, scoped to a project. Read out of each CLI's own on-disk history (formats differ
/// wildly), normalized to this shape so the UI can offer "resume" uniformly. `id` is what the agent's resume flag takes.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentConversationSummary {
    pub id: String,
    /// Registry entry id of the agent that owns this conversation (e.g. "claude").
    pub agent_ref_id: String,
    /// One-line label: the agent's own title where it has one, else the first user message.
    pub title: String,
    /// Optional longer blurb, when the agent stores one separately from the title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// ISO-8601; the agent's own last-activity field, or the transcript's mtime.
    pub updated_at: String,
    /// Which home dir the transcript was read out of. "system" is the daemon's own HOME, "account" a managed agent-account
    /// home. Resuming a row under a DIFFERENT home just gives the agent an id it has never seen, so this is what a client
    /// needs to relaunch under the home that owns the conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home: Option<AgentConversationHome>,
    /// Managed agent-account id: set only when `home` is "account".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

rt::string_enum! {
    pub enum AgentConversationHome { System = "system", Account = "account", ..Unknown }
}
default_is!(AgentConversationHome::System);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentConversationsResponse {
    /// Newest first, across every agent.
    pub conversations: Vec<AgentConversationSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenRequest {
    /// Registry entry id of an ide/file-explorer/browser target.
    pub target_id: String,
    /// Absolute path to open (a project folder).
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

rt::string_enum! {
    // Sessions: a live PTY (shell or agent) owned by the daemon. Open sessions for a project are that project's tabs; they
    // outlive client disconnects.

    pub enum SessionStatus { Running = "running", Exited = "exited" }
}
default_is!(SessionStatus::Running);

rt::string_enum! {
    /// Coarse liveness of a session, derived by the daemon (single source of truth).
    pub enum SessionActivityState { Working = "working", Waiting = "waiting", Idle = "idle" }
}
default_is!(SessionActivityState::Working);

rt::string_enum! {
    /// Why the session wants the user's eyes. "bell" = terminal BEL with no structural hook info; "needs-input"/"finished" come
    /// from agent hooks.
    pub enum SessionAttention { Bell = "bell", NeedsInput = "needs-input", Finished = "finished" }
}
default_is!(SessionAttention::Bell);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionActivity {
    pub state: SessionActivityState,
    pub attention: Option<SessionAttention>,
    /// ISO timestamp of the last PTY output, null before first output.
    pub last_output_at: Option<String>,
    /// ISO timestamp `attention` was raised, null while it is clear. Optional so pre-field payloads (and hand-built fixtures)
    /// still typecheck; the daemon always emits it.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub needs_attention_at: Option<Option<String>>,
}

/// Payload of the "session.activity" event (channel "sessions").
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionActivityEvent {
    pub id: String,
    pub activity: SessionActivity,
}

rt::string_enum! {
    /// Agents whose managed hooks report structural status to the daemon.
    pub enum AgentEventSource {
        Claude = "claude",
        Codex = "codex",
        Opencode = "opencode",
        Grok = "grok",
    }
}
default_is!(AgentEventSource::Claude);

/// Body of POST /api/sessions/:id/agent-event (unix-socket transport only).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentEventRequest {
    pub source: AgentEventSource,
    pub event: String,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

rt::string_enum! {
    pub enum AgentAccountAgent { Claude = "claude", Codex = "codex", Grok = "grok" }
}
default_is!(AgentAccountAgent::Claude);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentAccount {
    pub id: String,
    pub agent: AgentAccountAgent,
    pub label: String,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub needs_reauth: bool,
    /// Known login expiry (ISO), distinct from an automatically renewed access token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_expires_at: Option<String>,
    pub created_at: String,
    pub imported_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentAccountDefaults {
    pub claude: Option<String>,
    pub codex: Option<String>,
    pub grok: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentAccountsResponse {
    pub accounts: Vec<AgentAccount>,
    pub defaults: AgentAccountDefaults,
}

rt::string_enum! {
    /// [`ImportAgentAccountRequest::from_system`].
    pub enum ImportAgentAccountFromSystem { Grok = "grok" }
}
default_is!(ImportAgentAccountFromSystem::Grok);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportAgentAccountRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Import from a well-known credential file on the daemon host instead of an upload: `"grok"` reads
    /// `$GROK_HOME/auth.json` (else `~/.grok/auth.json`) — the file a terminal `grok login` writes. Unlike `from` (arbitrary
    /// path, unix-socket-only) this is a fixed server-side path, so it is allowed on the remote transport; no credential
    /// material crosses the wire either way.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_system: Option<ImportAgentAccountFromSystem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetAgentAccountDefaultsRequest {
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub claude: Option<Option<String>>,
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub codex: Option<Option<String>>,
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub grok: Option<Option<String>>,
}

rt::string_enum! {
    pub enum AgentAccountsEventType {
        AgentAccountsChanged = "agent-accounts.changed",
        GrokLinkChanged = "grok-link.changed",
        CodexLinkChanged = "codex-link.changed",
        ClaudeLinkChanged = "claude-link.changed",
    }
}
default_is!(AgentAccountsEventType::AgentAccountsChanged);

rt::string_enum! {
    /// The agents whose accounts link with a device code.
    pub enum DeviceLinkAgent { Grok = "grok", Codex = "codex" }
}
default_is!(DeviceLinkAgent::Grok);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceLink {
    pub url: String,
    pub user_code: String,
    pub expires_at: String,
}

rt::string_enum! {
    /// [`DeviceLinkStatus::state`].
    pub enum AccountLinkState { Idle = "idle", Linking = "linking" }
}
default_is!(AccountLinkState::Idle);

/// A device-code account link as the daemon reports it (`GET /api/agent-accounts/{grok,codex}/link`, and the
/// `grok-link.changed` / `codex-link.changed` event on the agent-accounts channel). `lastError` is the verdict of the most
/// recent failed or expired attempt, cleared when a new one starts or one succeeds. A granted link becomes a managed account
/// (`agent-accounts.changed`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceLinkStatus {
    pub state: AccountLinkState,
    pub link: Option<DeviceLink>,
    pub last_error: Option<String>,
}

/// The in-flight Claude sign-in: the Claude.ai authorize URL to open. The page it ends on shows a code to paste back.
/// In-memory on the daemon.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeOAuthLink {
    pub url: String,
    pub expires_at: String,
}

/// The Claude sign-in as the daemon reports it (`GET /api/agent-accounts/claude/link`, and `claude-link.changed` on the
/// agent-accounts channel). `lastError` as for `DeviceLinkStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeOAuthLinkStatus {
    pub state: AccountLinkState,
    pub link: Option<ClaudeOAuthLink>,
    pub last_error: Option<String>,
}

/// `POST /api/agent-accounts/claude/link/code`: the pasted `code#state`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubmitClaudeOAuthCodeRequest {
    pub code: String,
}

/// Sentinel `accountId` on a create-session request meaning "explicit System / host identity": resolve to no managed account
/// even when a per-agent default is set. Distinct from an OMITTED accountId, which resolves to the default. Managed account
/// ids are UUIDs, so this can never collide with a real one.
pub const SYSTEM_ACCOUNT_ID: &str = "system";

/// `SessionSummary.owner` / `CreateSessionRequest.owner`: what started a session Orquester owns.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "kind")]
pub enum SessionOwner {
    #[serde(rename = "workflow")]
    Workflow(WorkflowSessionOwner),
    #[serde(rename = "knowledge-indexer")]
    KnowledgeIndexer(KnowledgeSessionOwner),
}
impl SessionOwner {
    /// The `kind` tag.
    pub const fn kind(&self) -> &'static str {
        match self {
            SessionOwner::Workflow(_) => "workflow",
            SessionOwner::KnowledgeIndexer(_) => "knowledge-indexer",
        }
    }
}
impl Serialize for SessionOwner {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(tag = "kind", rename = "workflow")]
        struct Workflow<'a> {
            #[serde(flatten)]
            owner: &'a WorkflowSessionOwner,
        }
        match self {
            SessionOwner::Workflow(owner) => Workflow { owner }.serialize(serializer),
            // It writes its own `kind`.
            SessionOwner::KnowledgeIndexer(owner) => owner.serialize(serializer),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionSummary {
    pub id: String,
    pub kind: RegistryKind,
    /// Registry entry id this session was launched from (e.g. "bash", "claude").
    pub ref_id: String,
    /// Managed agent account this session was launched under, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub title: String,
    /// Project the tab belongs to ("" = not bound to a project).
    pub project_path: String,
    pub cwd: String,
    #[serde(with = "rt::serde_ext::int")]
    pub cols: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub rows: i64,
    pub status: SessionStatus,
    /// Per-project tab sort key (ascending); assigned by the daemon.
    #[serde(with = "rt::serde_ext::int")]
    pub order: i64,
    pub created_at: String,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// boxes: the box this terminal's shell runs in (Ephemeral AI VMs spec §8.8); absent = this host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub box_id: Option<String>,
    /// Chat design spec §5.2 migration: a `kind: "agent"` tab reattached from a record written before agent tabs became chat
    /// tabs. It keeps working as a terminal until the user closes it and the UI tags it "legacy terminal". Set only by
    /// `reattach()`; a fresh agent launch can no longer produce one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub legacy_agent_terminal: Option<bool>,
    /// Set when Orquester itself started this session: an automated workflow run (workflows spec §5.10: the tab shows a
    /// Workflow chip linking to the run, and the workflow tab sweeper may close it) or the Knowledge Graph plugin's indexer
    /// (a worker chat, never shown in the sidebar). Narrow on `owner.kind`; a client must ignore a kind it does not know.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<SessionOwner>,
    /// Agent-chat tabs only: the thread this one was forked from or delegated by (spec 2026-10-14 §6). Persisted on the tab
    /// record; a parent's children are the tabs naming it here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lineage: Option<ThreadLineage>,
    /// Agent-chat tabs only: the agent host has not created this tab's thread yet: its create or fork is in flight, or a
    /// fork's answer was lost and the daemon has not reconciled it. A client shows such a tab as starting, never as a chat
    /// that no longer exists, even when its stream answers `THREAD_NOT_FOUND`. Cleared with an explicit `false` in a
    /// `session.updated` once the host has the thread (a client merges summaries field-wise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_pending: Option<bool>,
    /// Agent-chat tabs only: the Agent Profile the chat launches with (spec 2026-10-18), or `null` for Global. Always present
    /// on a chat tab's summary: `null` rather than absent, because a client merges summaries field-wise and a switch back to
    /// Global must clear what it held. Read it through a sanitizer: an older daemon omits it (= unknown, treat as Global).
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<Option<String>>,
    /// Agent-chat tabs only: the chat hit its account's usage limit and has not resumed: the reset, the account, and where
    /// the automatic resume stands (`usage-limit.ts`). `null` once it resumed or the user sent a message: cleared with an
    /// explicit `null`, never by dropping the key (a client merges summaries field-wise). Absent from an older daemon (= not
    /// limited).
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub usage_limit: Option<Option<ChatUsageLimitState>>,
    /// Agent-chat tabs only: the chat was moved to another account after a usage limit, until the user dismisses the notice.
    /// `null` when there is none (explicit, as `usageLimit`).
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub limit_failover: Option<Option<ChatLimitFailover>>,
    /// Agent-chat tabs only: a busy account switch in flight (`agent-chat/busy-switch.ts`), persisted before each step so a
    /// daemon restart finishes it. While set, the daemon refuses other turns into the chat with `TURN_NOT_IDLE`. `null` when
    /// there is none: cleared with an explicit `null` (a client merges summaries field-wise). Absent from an older daemon (=
    /// none).
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub account_switch: Option<Option<ChatBusySwitchState>>,
    /// Agent-chat tabs only: the prompts scheduled to be sent into this chat, in send order
    /// (`agent-chat/scheduled-prompts.ts`). Published as `[]` once the last one went out or was cancelled: never by dropping
    /// the key (a client merges summaries field-wise). Absent from an older daemon, and on a chat that never had one (=
    /// none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_prompts: Option<Vec<ScheduledPromptView>>,
    // agent chat (kind "agent-chat") The seven derived fields of the chat design spec §6.4 / §7.1 (and the goals spec §4.7
    // for `goal`), so the tab strip, Attention Center, command palette and push gate render a chat tab's status without
    // opening a thread stream. This list is the contract those surfaces read; no surface may invent a name for one of them.
    // Absent for every other kind and for persisted records.

    /// A tool/command approval is open and needs a decision.
    #[serde(flatten)]
    pub chat: AgentChatSessionSummaryFields,
    /// Live activity snapshot; absent in persisted indexes and for exited sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<SessionActivity>,
    /// Agent-chat tabs only, never persisted: the merges this tab sent that its parent has not taken yet, and those addressed
    /// to it (spec 2026-10-14 §6). Absent when there are none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_merges: Option<Vec<PendingMergeBack>>,
}
extends!(SessionSummary.chat: AgentChatSessionSummaryFields);

// Thread lineage (spec 2026-10-14 §6)

/// `POST /api/sessions/:id/fork`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkSessionResponse {
    /// The new fork tab, in the parent's project.
    pub session: SessionSummary,
    pub lineage: ThreadLineage,
    pub strategy: ThreadForkStrategy,
    /// A continuation in another agent or account (`ForkSessionRequest.refId` / `accountId`): what its budgeted transcript
    /// carries. Absent for an ordinary fork, and when the host answered a repeat of a fork it had already made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff: Option<ForkHandoffSummary>,
}

/// A thread named by a lineage, as the daemon knows it now.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LineageSessionRef {
    pub session_id: String,
    /// The tab's title; the id when the tab is gone.
    pub title: String,
    /// False when the tab was closed (its thread deleted).
    pub exists: bool,
}

/// One child of a thread: a tab whose lineage names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineageChild {
    #[serde(flatten)]
    pub session: LineageSessionRef,
    pub relation: ThreadLineageRelation,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<ThreadForkPoint>,
    /// The child's own §6.4 status, for the children list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_session_status: Option<ThreadSessionStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_turn_state: Option<TurnState>,
}
extends!(LineageChild.session: LineageSessionRef);

/// `GET /api/sessions/:id/lineage`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionLineageResponse {
    pub session_id: String,
    pub lineage: Option<ThreadLineage>,
    pub parent: Option<LineageSessionRef>,
    /// Oldest first.
    pub children: Vec<LineageChild>,
    /// Merges waiting for a busy parent: this thread's own, and those addressed to it.
    pub pending_merges: Vec<PendingMergeBack>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateSessionRequest {
    pub kind: RegistryKind,
    pub ref_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub cols: Option<i64>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub rows: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Resume this past conversation (an id from GET /api/agents/conversations) instead of starting a fresh one. Ignored when
    /// the agent has no known resume flag; the daemon substitutes it into the entry's `resumeArgs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_conversation_id: Option<String>,
    /// A first line to TYPE into the fresh PTY (the daemon appends the newline). It is delivered exactly like keystrokes on
    /// `/input`: the shell, not the daemon, decides what to do with it: so it is never executed out-of-band and needs no
    /// quoting beyond what the user would type themselves. Capped at MAX_INITIAL_COMMAND chars; longer is a 400. Exists so a
    /// client-side "scaffold this project" flow doesn't have to race the shell's first prompt with a sleep + a droppable WS
    /// frame.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_command: Option<String>,
    /// The agent-chat launch block (agent chat design spec §6.1), required in practice for `kind: "agent-chat"` and ignored
    /// for every other kind: the model selection, the permission mode the session is started in, and an optional conversation
    /// to resume: one the adapter cannot use is refused at creation with 400 `RESUME_UNAVAILABLE` rather than opening a fresh
    /// thread the user believes is their old one.
    ///
    /// `accountId` is carried at the top level (shared with the terminal path); `chat.accountId` exists on the field type for
    /// host-side callers and clients may leave it unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<CreateAgentChatSessionFields>,
    /// The Agent Profile (`session-profiles.ts`) an agent-chat session launches with. Absent = Global (the agent's own
    /// setup), as for every client that predates profiles. Carried at the top level like `accountId`; `chat.profileId` exists
    /// on the field type for host-side callers. Any other kind naming one (non-null) is refused with 400 `INVALID_PROFILE`: a
    /// terminal launch always uses the agent's Global setup.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// Who starts this session (persisted on the tab record): a workflow run (workflows spec §5.10) or the Knowledge Graph
    /// plugin's indexer. Agent-chat sessions only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<SessionOwner>,
    /// boxes: run this terminal in that box (Ephemeral AI VMs spec §8.8, §13.3 "Watch"), whatever `projectPath` is: a
    /// temporary box's terminal sits in its chat's project. `cwd` defaults to the box user's home. Only plain shells; refused
    /// for a destroyed box. Without it, a terminal in a box project runs in that project's box anyway.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub box_id: Option<String>,
}

/// Longest `CreateSessionRequest.initialCommand` the daemon will type.
pub const MAX_INITIAL_COMMAND: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RenameSessionRequest {
    /// New label; empty/whitespace reverts to the registry entry's default name.
    pub title: String,
    /// This title is the client's **auto-seed** from the thread's first message (agent chat spec §7.7), not a rename the user
    /// typed.
    ///
    /// The two must be told apart: a provider that later reports a better name through `thread.metadata.updated` may replace
    /// a seed but must never overwrite a manual rename (§5.1). Without this flag the seed travels the same route as a rename,
    /// marks the thread manually renamed, and no provider retitle can ever fire: which is every real thread, because the
    /// client seeds on the first message.
    ///
    /// Ignored for terminal sessions, which have no such notion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReorderSessionsRequest {
    /// Project whose session tabs are being reordered.
    pub project_path: String,
    /// Session ids in the desired left-to-right order.
    pub ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionInputRequest {
    pub data: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionResizeRequest {
    #[serde(with = "rt::serde_ext::int")]
    pub cols: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub rows: i64,
}

/// Query parameters of `POST /api/sessions/:id/upload`: a file dropped/pasted onto a terminal. The request body is the raw
/// file bytes (`Content-Type: application/octet-stream`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionUploadRequest {
    /// Original filename (may be empty for clipboard images).
    pub name: String,
    /// MIME type if known (e.g. "image/png").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#type: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionUploadResponse {
    /// Absolute daemon-side path the agent can read.
    pub path: String,
    /// Final on-disk basename (sanitized).
    pub name: String,
    /// Bytes written.
    #[serde(with = "rt::serde_ext::int")]
    pub size: i64,
}

rt::string_enum! {
    // Browsers: a server-side headless Chromium tab owned by the daemon (one Chromium PROCESS per project, one CDP page per tab).
    // Streamed over /ws-browser.

    pub enum BrowserViewportMode { Desktop = "desktop", Mobile = "mobile" }
}
default_is!(BrowserViewportMode::Desktop);

rt::string_enum! {
    pub enum BrowserStatus {
        Stopped = "stopped",
        Starting = "starting",
        Running = "running",
        Crashed = "crashed",
        Error = "error",
    }
}
default_is!(BrowserStatus::Stopped);

rt::string_enum! {
    /// [`BrowserSummary::runs_in`].
    pub enum BrowserRunsIn { Host = "host", Box = "box" }
}
default_is!(BrowserRunsIn::Host);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserSummary {
    pub id: String,
    pub project_path: String,
    /// Last known URL (persisted; re-navigated to on relaunch).
    pub url: String,
    /// Last known page title ("" until first load).
    pub title: String,
    pub viewport_mode: BrowserViewportMode,
    /// Per-project tab sort key (ascending); assigned by the daemon.
    #[serde(with = "rt::serde_ext::int")]
    pub order: i64,
    pub created_at: String,
    pub status: BrowserStatus,
    /// False when Chromium had to be launched with --no-sandbox (UI shows a warning).
    pub sandboxed: bool,
    /// Launch/runtime error tail when status === "error".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// boxes: where the tab's Chromium runs. "box": inside the project's Linux VM (its localhost is the VM's). Absent from
    /// older daemons, which only ran it on the host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runs_in: Option<BrowserRunsIn>,
    /// boxes: while status === "starting", the launch's latest step (installing Chromium in the VM).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateBrowserRequest {
    pub project_path: String,
    /// Initial URL; defaults to "about:blank".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserSuggestionsResponse {
    /// Detected dev-server origins for the project, most recent first (≤ 8).
    pub urls: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserPickRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserPickTargetAccessibility {
    pub role: String,
    pub name: String,
}

// Design Mode pick payload. Extracted in-page, then RE-CLAMPED server-side (see apps/daemon/src/browser-pick.ts): page output
// is hostile.

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserPickTarget {
    pub tag_name: String,
    /// Verified-unique CSS selector (bottom-up, :nth-of-type disambiguated).
    pub selector: String,
    /// Human-readable ancestor path, e.g. "div#app > main > button.save".
    pub element_path: String,
    pub css_classes: Vec<String>,
    /// Allow-listed attributes only.
    pub attributes: IndexMap<String, String>,
    /// ~16-property getComputedStyle subset.
    pub computed_styles: IndexMap<String, String>,
    pub rect_viewport: BrowserPickRect,
    pub accessibility: BrowserPickTargetAccessibility,
    /// React _debugSource, when the dev build provides it: "file:line:col".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub react_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub react_components: Option<Vec<String>>,
    pub text_snippet: String,
    /// outerHTML, scripts stripped, ≤ 4096 chars.
    pub html_snippet: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserPickViewport {
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserPickPage {
    /// Origin + path only (query/hash stripped).
    pub url: String,
    pub title: String,
    pub viewport: BrowserPickViewport,
    pub viewport_mode: BrowserViewportMode,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserPickPayload {
    pub page: BrowserPickPage,
    pub target: BrowserPickTarget,
    /// Cropped PNG (element rect + 8px pad), base64, ≤ 2 MB; omitted on overflow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_base64: Option<String>,
}

// /ws-browser wire protocol. Server→client pixels are BINARY frames: [u8 type=BROWSER_FRAME_TYPE_JPEG][36-byte tab id (uuid
// ascii)][JPEG bytes]. Everything else is JSON text.

pub const BROWSER_FRAME_TYPE_JPEG: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserStateMessage {
    pub id: String,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub viewport_mode: BrowserViewportMode,
    pub status: BrowserStatus,
    pub sandboxed: bool,
}

/// The daemon's JSON frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum BrowserServerJsonMessage {
    State(BrowserStateMessage),
    Picked {
        id: String,
        payload: BrowserPickPayload,
    },
    /// Remote focus moved onto (true) / off (false) a text-editable element: drives the mobile client's auto keyboard raise/dismiss.
    Focus {
        id: String,
        editable: bool,
    },
    End {
        id: String,
    },
    Pong,
}

rt::string_enum! {
    pub enum BrowserPointerKind { Move = "move", Down = "down", Up = "up" }
}
rt::string_enum! {
    pub enum BrowserPointerButton { None = "none", Left = "left", Middle = "middle", Right = "right" }
}
rt::string_enum! {
    pub enum BrowserKeyKind { Down = "down", Up = "up", Char = "char" }
}
rt::string_enum! {
    pub enum BrowserTouchKind { Start = "start", Move = "move", End = "end" }
}
rt::string_enum! {
    pub enum BrowserNavAction { Goto = "goto", Back = "back", Forward = "forward", Reload = "reload" }
}

/// One finger of a `touch` message.
#[derive(Clone, Copy, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct BrowserTouchPoint {
    pub x: f64,
    pub y: f64,
}

/// The client's frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum BrowserClientMessage {
    Sub {
        id: String,
    },
    Unsub {
        id: String,
    },
    Pointer {
        id: String,
        kind: BrowserPointerKind,
        x: f64,
        y: f64,
        button: BrowserPointerButton,
        #[serde(with = "rt::serde_ext::int")]
        modifiers: i64,
        #[serde(with = "rt::serde_ext::int")]
        click_count: i64,
    },
    Wheel {
        id: String,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    Key {
        id: String,
        kind: BrowserKeyKind,
        key: String,
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(with = "rt::serde_ext::int")]
        modifiers: i64,
        /// DOM keyCode → CDP windowsVirtualKeyCode; required for Chromium to act on non-printable keys (Backspace/Delete/arrows/Enter).
        #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
        key_code: Option<i64>,
    },
    Touch {
        id: String,
        kind: BrowserTouchKind,
        points: Vec<BrowserTouchPoint>,
    },
    /// Client clipboard text → CDP Input.insertText into the remote focus (the remote Chromium cannot see the viewer's clipboard).
    InsertText {
        id: String,
        text: String,
    },
    Nav {
        id: String,
        action: BrowserNavAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    Viewport {
        id: String,
        mode: BrowserViewportMode,
    },
    Pick {
        id: String,
        on: bool,
    },
    Ping,
}

/// One message of the `/events` stream. A payload TS left `undefined` is absent from its JSON, so a missing field is no error.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EventMessage<TPayload = Value> {
    pub id: String,
    pub channel: String,
    pub r#type: String,
    pub created_at: String,
    pub payload: TPayload,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemCpuLoad {
    pub percent: f64,
    #[serde(with = "rt::serde_ext::int")]
    pub cores: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemMemory {
    #[serde(with = "rt::serde_ext::int")]
    pub total_bytes: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub available_bytes: i64,
    pub used_percent: f64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemWorkspacesDisk {
    #[serde(with = "rt::serde_ext::int_opt")]
    pub total_bytes: Option<i64>,
    #[serde(with = "rt::serde_ext::int_opt")]
    pub free_bytes: Option<i64>,
    pub used_percent: Option<f64>,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemNetworkRates {
    pub rx_bps: f64,
    pub tx_bps: f64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemDiskIoRates {
    pub read_bps: f64,
    pub write_bps: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemHostInfo {
    pub hostname: String,
    pub kernel: String,
    pub arch: String,
    pub user: String,
}

// System status: host observability for a headless VPS. Linux-only (everything is read from /proc); off Linux each response
// is `supported: false` with zeroed or empty data, the same host-gating shape FsCapabilitiesResponse uses.

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemResourcesResponse {
    /// False when the host has no /proc (non-Linux); the values below are then zeroed.
    pub supported: bool,
    /// Whole-host CPU load, averaged over the interval between the last two reads.
    pub cpu: SystemCpuLoad,
    /// `availableBytes` is MemAvailable, not MemFree: reclaimable page cache is not "used".
    pub memory: SystemMemory,
    /// Filesystem holding the file-browser sandbox root (where projects live). The three numbers are `null` when the volume
    /// could not be measured (statfs failed, or the host is not Linux): "unknown", which a client must render differently
    /// from a genuine 0 bytes / 0% full.
    pub workspaces_disk: SystemWorkspacesDisk,
    /// Bytes/s over every non-virtual network interface (loopback, veth, bridges excluded). Null until two samples exist.
    /// Absent from daemons that predate it.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub network: Option<Option<SystemNetworkRates>>,
    /// Bytes/s read from / written to whole block devices. Null until two samples exist.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub disk_io: Option<Option<SystemDiskIoRates>>,
    /// 1, 5 and 15 minute load averages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_average: Option<[f64; 3]>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub uptime_seconds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<SystemHostInfo>,
}

rt::string_enum! {
    /// Linux scheduler state of a process, from /proc/<pid>/stat.
    pub enum SystemProcessState {
        Running = "running",
        Sleeping = "sleeping",
        DiskWait = "disk-wait",
        Stopped = "stopped",
        Zombie = "zombie",
        Idle = "idle",
        Other = "other",
    }
}
default_is!(SystemProcessState::Running);

rt::string_enum! {
    /// Orquester infrastructure a process row is, for highlighting.
    pub enum SystemProcessRole { Daemon = "daemon", AgentHost = "agent-host", Tmux = "tmux" }
}
default_is!(SystemProcessRole::Daemon);

/// One process on the host (GET /api/system/processes).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemProcessInfo {
    #[serde(with = "rt::serde_ext::int")]
    pub pid: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub ppid: i64,
    /// Kernel comm name (truncated to 15 chars by Linux).
    pub name: String,
    /// Full argv, space-joined; falls back to `name` when argv is empty.
    pub cmdline: String,
    #[serde(with = "rt::serde_ext::int")]
    pub rss_bytes: i64,
    /// Session whose tmux pane is the nearest ancestor, when the pid belongs to one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Inside this daemon's own tree: started by Orquester. Daemons that predate whole-host listing omit it (and list only
    /// their own tree, where every row is managed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub managed: Option<bool>,
    /// `/api/system/processes/kill` would accept it: a process of this daemon's own tree or of the user the daemon runs as:
    /// the same processes that user could signal from a terminal tab: minus the daemon, the tmux server, the agent host and
    /// every process they run under. Daemons that predate it omit it; there only a managed row without a `role` is a target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stoppable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<SystemProcessRole>,
    /// Share of the whole host's CPU (every core together = 100) since the previous scan. Null on the first sight of a
    /// process or after a long gap between scans.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<Option<f64>>,
    /// Block I/O bytes/s since the previous scan. Null when not measurable: the kernel only exposes /proc/<pid>/io to the
    /// process owner, and the first scan has nothing to subtract from.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub disk_read_bps: Option<Option<f64>>,
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub disk_write_bps: Option<Option<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<SystemProcessState>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub threads: Option<i64>,
    /// Epoch milliseconds.
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    /// Owner's user name, or the numeric uid when /etc/passwd does not name it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

rt::string_enum! {
    /// `GET /api/system/processes?scope=`: `tree` (the default) lists only this daemon's own tree: what clients that predate
    /// whole-host listing expect, as they offer Stop on every row; `host` lists every user-space process.
    pub enum SystemProcessesScope { Tree = "tree", Host = "host" }
}
default_is!(SystemProcessesScope::Tree);

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemProcessesResponse {
    pub supported: bool,
    /// The daemon's own pid: a tree root, and never a valid kill target.
    #[serde(with = "rt::serde_ext::int")]
    pub daemon_pid: i64,
    /// Flat list (parent before child is not guaranteed); ascending by pid. Kernel threads are never listed; `managed` marks
    /// this daemon's own tree.
    pub processes: Vec<SystemProcessInfo>,
}

/// `GET /api/system/processes/:pid`: what one process' expanded row shows on top of its [`SystemProcessInfo`], read on demand
/// rather than for every scan. The kernel lets only the owner resolve exe, cwd and fd, so for another user's process those
/// are `null`; a gone pid answers `found: false`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemProcessDetailsResponse {
    pub supported: bool,
    pub found: bool,
    #[serde(with = "rt::serde_ext::int")]
    pub pid: i64,
    /// Epoch milliseconds, so a client can tell the process it asked about from one that was handed the same pid since. Null
    /// when unreadable.
    #[serde(with = "rt::serde_ext::int_opt")]
    pub started_at: Option<i64>,
    /// Resolved /proc/<pid>/exe; a binary replaced on disk ends in " (deleted)".
    pub exe: Option<String>,
    /// Resolved /proc/<pid>/cwd.
    pub cwd: Option<String>,
    /// Entries in /proc/<pid>/fd.
    #[serde(with = "rt::serde_ext::int_opt")]
    pub open_files: Option<i64>,
    /// cgroup path (the v2 unified one when present), e.g. "/system.slice/orquester.service".
    pub cgroup: Option<String>,
}

rt::string_enum! {
    /// What a kill sends: a SIGTERM the process may handle, or an uncatchable SIGKILL.
    pub enum KillProcessSignal { Sigterm = "SIGTERM", Sigkill = "SIGKILL" }
}
default_is!(KillProcessSignal::Sigterm);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KillProcessRequest {
    #[serde(with = "rt::serde_ext::int")]
    pub pid: i64,
    /// Absent means SIGTERM, which is all a client that predates the choice asks for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<KillProcessSignal>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KillProcessResponse {
    pub ok: bool,
    /// How many pids (the target plus its descendants) were signalled.
    #[serde(with = "rt::serde_ext::int")]
    pub killed: i64,
    /// The signal that was sent. Absent from a daemon that predates the choice and so sent SIGTERM whatever was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<KillProcessSignal>,
}

rt::string_enum! {
    /// Why a kill was refused. Discriminated so a client can tell "you cannot touch that one" (protected/unmanaged) from "this
    /// host cannot do it at all" (unsupported) without matching on the human-readable message.
    pub enum KillProcessErrorCode {
        InvalidPid = "INVALID_PID",
        InvalidSignal = "INVALID_SIGNAL",
        ProcessNotManaged = "PROCESS_NOT_MANAGED",
        ProcessProtected = "PROCESS_PROTECTED",
        UnsupportedPlatform = "UNSUPPORTED_PLATFORM",
    }
}
default_is!(KillProcessErrorCode::InvalidPid);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KillProcessErrorResponse {
    pub code: KillProcessErrorCode,
    pub message: String,
}

/// A listening TCP socket owned by a process in the daemon's tree.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemPortInfo {
    #[serde(with = "rt::serde_ext::int")]
    pub port: i64,
    /// Decoded bind address, e.g. "127.0.0.1", "0.0.0.0", "::".
    pub address: String,
    #[serde(with = "rt::serde_ext::int")]
    pub pid: i64,
    pub process_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemPortsResponse {
    pub supported: bool,
    /// Ascending by port, then pid, then address.
    pub ports: Vec<SystemPortInfo>,
}

/// The daemon as [`HttpOrquesterApiClient`] reaches it.
#[async_trait(?Send)]
pub trait OrquesterApi {
    /// boxes: with `project_path`, the prerequisites where that project's desktops run (its VM for a box project).
    async fn desktop_host_status(&self, project_path: Option<&str>) -> rt::Result<DesktopHostStatus>;
    async fn list_desktops(&self, project_path: &str) -> rt::Result<Vec<DesktopSummary>>;
    async fn desktop_suggestions(&self, project_path: &str) -> rt::Result<DesktopSuggestionsResponse>;
    async fn create_desktop(&self, request: &CreateDesktopRequest) -> rt::Result<DesktopSummary>;
    async fn stop_desktop(&self, id: &str) -> rt::Result<DesktopSummary>;
    async fn restart_desktop(&self, id: &str) -> rt::Result<DesktopSummary>;
    /// Switch the video backend (restarts only the stream).
    async fn update_desktop(&self, id: &str, request: &UpdateDesktopRequest) -> rt::Result<DesktopSummary>;
    async fn close_desktop(&self, id: &str) -> rt::Result<()>;
    async fn launch_desktop_app(&self, id: &str, request: &LaunchAppRequest) -> rt::Result<DesktopAppSummary>;
    async fn stop_desktop_app(&self, id: &str, app_id: &str, force: bool) -> rt::Result<()>;
    async fn desktop_window_action(&self, id: &str, window_id: &str, action: DesktopWindowAction) -> rt::Result<()>;
    async fn health(&self) -> rt::Result<HealthResponse>;
    async fn info(&self) -> rt::Result<ServerInfoResponse>;
    async fn daemon_config(&self) -> rt::Result<DaemonConfig>;
    async fn client_config(&self) -> rt::Result<ClientConfig>;
    async fn list_workspaces(&self) -> rt::Result<Vec<WorkspaceSummary>>;
    async fn list_projects(&self, workspace: &str) -> rt::Result<Vec<ProjectSummary>>;
    async fn usage(&self, force: bool) -> rt::Result<UsageResponse>;
    /// `range` is "24h" or "<N>d" (1–90); days are cut in `time_zone`. `force` waits for a fresh scan.
    async fn usage_history(&self, range: &str, time_zone: &str, force: bool) -> rt::Result<UsageHistoryResponse>;
    /// Machines (`machine_routes`): tailnet peers and paired machines with the owner's policy.
    async fn list_machines(&self) -> rt::Result<MachinesResponse>;
    async fn get_machine(&self, id: &str) -> rt::Result<MachineResponse>;
    /// Owner only.
    async fn update_machine(&self, id: &str, request: &UpdateMachineRequest) -> rt::Result<MachineResponse>;
    /// Owner only: unpairs a paired machine; resets an unpaired peer's policy.
    async fn remove_machine(&self, id: &str) -> rt::Result<RemoveMachineResponse>;
    /// Owner only; call again with `accept_host_key_fingerprint` after a `confirm-host-key` answer.
    async fn pair_machine_over_ssh(&self, id: &str, request: &PairMachineOverSshRequest) -> rt::Result<PairMachineOverSshResponse>;
    async fn wake_machine(&self, id: &str) -> rt::Result<WakeMachineResponse>;
    async fn restart_machine(&self, id: &str) -> rt::Result<RestartMachineResponse>;
}

#[derive(Clone, Default)]
pub struct HttpApiClientOptions {
    pub base_url: String,
    /// The bearer: a session or API token (`auth_routes`), never the password.
    pub password: Option<String>,
    /// `rt::fetch::global_fetch()` when absent.
    pub fetch: Option<FetchFn>,
}

/// The reference client: every method is one request with the bearer. A status outside 2xx is the error `Orquester API request
/// failed: <status> <statusText>`.
pub struct HttpOrquesterApiClient {
    base_url: String,
    password: Option<String>,
    fetch_impl: FetchFn,
}

/// `HttpOrquesterApiClient.deleteSessionProfile`'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeleteSessionProfileOptions {
    /// The delete guard's precondition: the ids of the workflows the caller showed as using the profile (empty: none); a mismatch is a
    /// 409 `WORKFLOW_USES_CHANGED`.
    pub expect_workflow_uses: Option<Vec<String>>,
}

/// TS `{ ok: true }`: what a file-browser mutation answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FsOpResult {
    pub ok: bool,
}

#[async_trait(?Send)]
impl OrquesterApi for HttpOrquesterApiClient {
    async fn desktop_host_status(&self, project_path: Option<&str>) -> rt::Result<DesktopHostStatus> {
        let path = match project_path.filter(|path| !path.is_empty()) {
            Some(path) => format!("{}?projectPath={}", desktop_routes::HOST, encode_uri_component(path)),
            None => desktop_routes::HOST.to_owned(),
        };
        self.get(&path).await
    }
    async fn list_desktops(&self, project_path: &str) -> rt::Result<Vec<DesktopSummary>> {
        self.get(&format!("{}?projectPath={}", desktop_routes::LIST, encode_uri_component(project_path))).await
    }
    async fn desktop_suggestions(&self, project_path: &str) -> rt::Result<DesktopSuggestionsResponse> {
        self.get(&format!("{}?projectPath={}", desktop_routes::SUGGESTIONS, encode_uri_component(project_path))).await
    }
    async fn create_desktop(&self, request: &CreateDesktopRequest) -> rt::Result<DesktopSummary> {
        self.post(desktop_routes::CREATE, request).await
    }
    async fn stop_desktop(&self, id: &str) -> rt::Result<DesktopSummary> {
        self.post_empty(&desktop_routes::stop(id)).await
    }
    async fn restart_desktop(&self, id: &str) -> rt::Result<DesktopSummary> {
        self.post_empty(&desktop_routes::restart(id)).await
    }
    async fn update_desktop(&self, id: &str, request: &UpdateDesktopRequest) -> rt::Result<DesktopSummary> {
        self.send("PATCH", &desktop_routes::desktop(id), Some(rt::json::stringify(request))).await
    }
    async fn close_desktop(&self, id: &str) -> rt::Result<()> {
        self.delete(&desktop_routes::desktop(id)).await.map(|IgnoredAny| ())
    }
    async fn launch_desktop_app(&self, id: &str, request: &LaunchAppRequest) -> rt::Result<DesktopAppSummary> {
        self.post(&desktop_routes::apps(id), request).await
    }
    async fn stop_desktop_app(&self, id: &str, app_id: &str, force: bool) -> rt::Result<()> {
        let path = format!("{}{}", desktop_routes::app(id, app_id), if force { "?force=1" } else { "" });
        self.delete(&path).await.map(|IgnoredAny| ())
    }
    async fn desktop_window_action(&self, id: &str, window_id: &str, action: DesktopWindowAction) -> rt::Result<()> {
        self.post_empty(&desktop_routes::window_action(id, window_id, action)).await.map(|IgnoredAny| ())
    }
    async fn health(&self) -> rt::Result<HealthResponse> {
        self.get("/health").await
    }
    async fn info(&self) -> rt::Result<ServerInfoResponse> {
        self.get("/api/info").await
    }
    async fn daemon_config(&self) -> rt::Result<DaemonConfig> {
        self.get("/api/config/daemon").await
    }
    async fn client_config(&self) -> rt::Result<ClientConfig> {
        self.get("/api/config/client").await
    }
    async fn list_workspaces(&self) -> rt::Result<Vec<WorkspaceSummary>> {
        self.get("/api/workspaces").await
    }
    async fn list_projects(&self, workspace: &str) -> rt::Result<Vec<ProjectSummary>> {
        self.get(&format!("/api/workspaces/{}/projects", encode_uri_component(workspace))).await
    }
    async fn usage(&self, force: bool) -> rt::Result<UsageResponse> {
        self.get(&format!("/api/usage{}", if force { "?refresh=1" } else { "" })).await
    }
    async fn usage_history(&self, range: &str, time_zone: &str, force: bool) -> rt::Result<UsageHistoryResponse> {
        let mut query = UrlSearchParams::from_pairs([("range", range), ("tz", time_zone)]);
        if force {
            query.set("refresh", "1");
        }
        self.get(&format!("/api/usage/history?{query}")).await
    }
    async fn list_machines(&self) -> rt::Result<MachinesResponse> {
        self.get(machine_routes::LIST).await
    }
    async fn get_machine(&self, id: &str) -> rt::Result<MachineResponse> {
        self.get(&machine_routes::machine(id)).await
    }
    async fn update_machine(&self, id: &str, request: &UpdateMachineRequest) -> rt::Result<MachineResponse> {
        self.send("PATCH", &machine_routes::machine(id), Some(rt::json::stringify(request))).await
    }
    async fn remove_machine(&self, id: &str) -> rt::Result<RemoveMachineResponse> {
        self.delete(&machine_routes::machine(id)).await
    }
    async fn pair_machine_over_ssh(&self, id: &str, request: &PairMachineOverSshRequest) -> rt::Result<PairMachineOverSshResponse> {
        self.post(&machine_routes::pair_ssh(id), request).await
    }
    async fn wake_machine(&self, id: &str) -> rt::Result<WakeMachineResponse> {
        self.post_empty(&machine_routes::wake(id)).await
    }
    async fn restart_machine(&self, id: &str) -> rt::Result<RestartMachineResponse> {
        self.post_empty(&machine_routes::restart(id)).await
    }
}

impl HttpOrquesterApiClient {
    /// A client of the daemon at `base_url` (one trailing `/` is dropped).
    pub fn new(options: HttpApiClientOptions) -> Self {
        HttpOrquesterApiClient {
            base_url: options.base_url.strip_suffix('/').unwrap_or(&options.base_url).to_owned(),
            password: options.password,
            fetch_impl: options.fetch.unwrap_or_else(rt::fetch::global_fetch),
        }
    }

    pub async fn create_project(&self, workspace: &str, req: &CreateProjectRequest) -> rt::Result<ProjectSummary> {
        self.post(&format!("/api/workspaces/{}/projects", encode_uri_component(workspace)), req).await
    }
    pub async fn list_project_templates(&self) -> rt::Result<ProjectTemplatesResponse> {
        self.get("/api/templates").await
    }
    pub async fn list_repos(&self, account_id: &str) -> rt::Result<Vec<RepoSummary>> {
        self.get(&format!("/api/accounts/{}/repos", encode_uri_component(account_id))).await
    }
    pub async fn list_owners(&self, account_id: &str) -> rt::Result<Vec<OwnerSummary>> {
        self.get(&format!("/api/accounts/{}/orgs", encode_uri_component(account_id))).await
    }
    pub async fn set_account_token(&self, account_id: &str, token: &str, token_expires_at: Option<&str>) -> rt::Result<()> {
        let mut body = json!({ "token": token });
        if let Some(at) = token_expires_at.filter(|at| !at.is_empty()) {
            body["tokenExpiresAt"] = at.into();
        }
        self.post(&format!("/api/accounts/{}/token", encode_uri_component(account_id)), &body).await.map(|IgnoredAny| ())
    }
    /// Streams the file as the raw body.
    pub async fn upload_session_file(&self, id: &str, meta: &SessionUploadRequest, data: UploadData) -> rt::Result<SessionUploadResponse> {
        let query = [("name", Some(meta.name.as_str())), ("type", meta.r#type.as_deref())];
        self.post_bytes(&format!("/api/sessions/{}/upload", encode_uri_component(id)), &query, data).await
    }
    /// Streams the file as the raw body.
    pub async fn upload_fs_entry(&self, meta: &FsUploadRequest, data: UploadData) -> rt::Result<FsUploadResponse> {
        let on_conflict = meta.on_conflict.as_ref().map(|policy| policy.as_str());
        let query =
            [("destDir", Some(meta.dest_dir.as_str())), ("relativePath", Some(meta.relative_path.as_str())), ("onConflict", on_conflict)];
        self.post_bytes("/api/fs/upload", &query, data).await
    }
    pub async fn get_fs_capabilities(&self) -> rt::Result<FsCapabilitiesResponse> {
        self.get("/api/fs/capabilities").await
    }

    // Host storage (Settings → Host status → Storage); see `storage`.

    pub async fn storage_status(&self) -> rt::Result<StorageStatusResponse> {
        self.get(storage_routes::STATUS).await
    }
    pub async fn start_storage_scan(&self, request: &StorageScanRequest) -> rt::Result<StorageStatusResponse> {
        self.post(storage_routes::SCAN, request).await
    }
    pub async fn cancel_storage_scan(&self) -> rt::Result<StorageStatusResponse> {
        self.delete(storage_routes::SCAN).await
    }
    pub async fn storage_tree(&self, volume: &str, path: Option<&str>, depth: Option<i64>) -> rt::Result<StorageTreeResponse> {
        let mut query = UrlSearchParams::from_pairs([("volume", volume)]);
        if let Some(path) = path {
            query.set("path", path);
        }
        if let Some(depth) = depth {
            query.set("depth", depth.to_string());
        }
        self.get(&format!("{}?{query}", storage_routes::TREE)).await
    }
    pub async fn delete_storage_entry(&self, request: &StorageDeleteRequest) -> rt::Result<StorageDeleteResponse> {
        self.post(storage_routes::DELETE, request).await
    }
    pub async fn rename_storage_entry(&self, request: &StorageRenameRequest) -> rt::Result<StorageRenameResponse> {
        self.post(storage_routes::RENAME, request).await
    }

    // Device-code account links (Settings → Accounts) for Grok and Codex. Start returns the prompt to show the user; the daemon polls
    // the provider itself and broadcasts `<agent>-link.changed` on the agent-accounts channel as the state moves.

    pub async fn get_device_link(&self, agent: DeviceLinkAgent) -> rt::Result<DeviceLinkStatus> {
        self.get(&format!("/api/agent-accounts/{agent}/link")).await
    }
    pub async fn start_device_link(&self, agent: DeviceLinkAgent) -> rt::Result<DeviceLink> {
        self.post_empty(&format!("/api/agent-accounts/{agent}/link")).await
    }
    pub async fn cancel_device_link(&self, agent: DeviceLinkAgent) -> rt::Result<DeviceLinkStatus> {
        self.delete(&format!("/api/agent-accounts/{agent}/link")).await
    }

    // The Claude account's sign-in link: start returns the authorize URL, the pasted code completes it as a managed account;
    // `claude-link.changed` carries the state.

    pub async fn get_claude_oauth_link(&self) -> rt::Result<ClaudeOAuthLinkStatus> {
        self.get("/api/agent-accounts/claude/link").await
    }
    pub async fn start_claude_oauth_link(&self) -> rt::Result<ClaudeOAuthLink> {
        self.post_empty("/api/agent-accounts/claude/link").await
    }
    pub async fn submit_claude_oauth_code(&self, req: &SubmitClaudeOAuthCodeRequest) -> rt::Result<AgentAccount> {
        self.post("/api/agent-accounts/claude/link/code", req).await
    }
    pub async fn cancel_claude_oauth_link(&self) -> rt::Result<ClaudeOAuthLinkStatus> {
        self.delete("/api/agent-accounts/claude/link").await
    }

    pub async fn delete_fs_entry(&self, path: &str) -> rt::Result<FsOpResult> {
        self.delete(&format!("/api/fs?path={}", encode_uri_component(path))).await
    }
    pub async fn rename_fs_entry(&self, path: &str, new_name: &str) -> rt::Result<FsOpResult> {
        self.post("/api/fs/rename", &json!({ "path": path, "newName": new_name })).await
    }

    // Agent Profiles (`session_profiles`). Every mutation carries the profile's revision; a stale one is a 409 `PROFILE_CONFLICT`,
    // thrown like any other failed request.

    pub async fn list_session_profiles(&self) -> rt::Result<SessionProfileListResponse> {
        self.get(session_profile_routes::LIST).await
    }
    pub async fn get_session_profile(&self, profile_id: &str) -> rt::Result<SessionProfileDetail> {
        self.get(&session_profile_routes::profile(profile_id)).await
    }
    pub async fn create_session_profile(&self, request: &CreateSessionProfileRequest) -> rt::Result<SessionProfileDetail> {
        self.post(session_profile_routes::LIST, request).await
    }
    pub async fn update_session_profile(&self, profile_id: &str, request: &UpdateSessionProfileRequest) -> rt::Result<SessionProfileDetail> {
        self.put(&session_profile_routes::profile(profile_id), request).await
    }
    pub async fn delete_session_profile(
        &self,
        profile_id: &str,
        revision: &str,
        options: &DeleteSessionProfileOptions,
    ) -> rt::Result<DeleteSessionProfileResponse> {
        let expect = match &options.expect_workflow_uses {
            None => String::new(),
            Some(ids) => format!("&expectWorkflowUses={}", encode_uri_component(&ids.join(","))),
        };
        let profile = session_profile_routes::profile(profile_id);
        self.delete(&format!("{profile}?revision={}{expect}", encode_uri_component(revision))).await
    }
    /// The workflows whose agent blocks launch with the profile (the delete guard's list).
    pub async fn get_profile_workflow_references(&self, profile_id: &str) -> rt::Result<ProfileReferencesResponse> {
        self.get(&workflow_routes::profile_references(profile_id)).await
    }
    /// `request` is `{}` by default.
    pub async fn duplicate_session_profile(
        &self,
        profile_id: &str,
        request: &DuplicateSessionProfileRequest,
    ) -> rt::Result<SessionProfileDetail> {
        self.post(&session_profile_routes::duplicate(profile_id), request).await
    }
    pub async fn get_session_profile_item(&self, profile_id: &str, item_id: &str) -> rt::Result<SessionProfileItemDetail> {
        self.get(&session_profile_routes::item(profile_id, item_id)).await
    }
    pub async fn create_session_profile_item(
        &self,
        profile_id: &str,
        request: &CreateSessionProfileItemRequest,
    ) -> rt::Result<SessionProfileMutationResponse> {
        self.post(&session_profile_routes::items(profile_id), request).await
    }
    pub async fn update_session_profile_item(
        &self,
        profile_id: &str,
        item_id: &str,
        request: &UpdateSessionProfileItemRequest,
    ) -> rt::Result<SessionProfileMutationResponse> {
        self.put(&session_profile_routes::item(profile_id, item_id), request).await
    }
    pub async fn delete_session_profile_item(&self, profile_id: &str, item_id: &str, revision: &str) -> rt::Result<SessionProfileMutationResponse> {
        let item = session_profile_routes::item(profile_id, item_id);
        self.delete(&format!("{item}?revision={}", encode_uri_component(revision))).await
    }
    pub async fn set_session_profile_item_enabled(
        &self,
        profile_id: &str,
        item_id: &str,
        revision: &str,
        enabled: bool,
    ) -> rt::Result<SessionProfileMutationResponse> {
        let body = json!({ "revision": revision, "enabled": enabled });
        self.post(&session_profile_routes::item_enabled(profile_id, item_id), &body).await
    }
    pub async fn read_session_profile_instructions(&self, profile_id: &str) -> rt::Result<SessionProfileInstructionsResponse> {
        self.get(&session_profile_routes::instructions(profile_id)).await
    }
    pub async fn write_session_profile_instructions(&self, profile_id: &str, revision: &str, text: &str) -> rt::Result<SessionProfileDetail> {
        self.put(&session_profile_routes::instructions(profile_id), &json!({ "revision": revision, "text": text })).await
    }
    pub async fn get_session_profile_prepare_status(&self, profile_id: &str) -> rt::Result<SessionProfilePrepareStatusResponse> {
        self.get(&session_profile_routes::prepare_status(profile_id)).await
    }
    pub async fn get_session_profile_global_source(
        &self,
        profile_id: &str,
        agent: AgentProfileAgentId,
    ) -> rt::Result<SessionProfileGlobalSourceResponse> {
        let path = session_profile_routes::import_global(profile_id);
        self.get(&format!("{path}?agent={}", encode_uri_component(agent.as_str()))).await
    }
    pub async fn import_session_profile_from_global(
        &self,
        profile_id: &str,
        request: &ImportSessionProfileFromGlobalRequest,
    ) -> rt::Result<SessionProfileImportResponse> {
        self.post(&session_profile_routes::import_global(profile_id), request).await
    }
    pub async fn scan_session_profile_git_import(
        &self,
        profile_id: &str,
        request: &SessionProfileImportGitRequest,
    ) -> rt::Result<ProfileImportScanResponse> {
        self.post(&session_profile_routes::import_git(profile_id), request).await
    }
    /// Streams a `.zip` or `.md` file as the raw body (never base64); the daemon extracts and scans it.
    pub async fn scan_session_profile_upload(&self, profile_id: &str, name: &str, data: UploadData) -> rt::Result<ProfileImportScanResponse> {
        self.post_bytes(&session_profile_routes::import_upload(profile_id), &[("name", Some(name))], data).await
    }
    pub async fn take_session_profile_import(
        &self,
        profile_id: &str,
        import_id: &str,
        request: &TakeSessionProfileImportRequest,
    ) -> rt::Result<SessionProfileImportResponse> {
        self.post(&session_profile_routes::import_scan(profile_id, import_id), request).await
    }
    pub async fn copy_session_profile_items(
        &self,
        profile_id: &str,
        request: &CopySessionProfileItemsRequest,
    ) -> rt::Result<SessionProfileImportResponse> {
        self.post(&session_profile_routes::copy_from(profile_id), request).await
    }
    pub async fn add_session_profile_plugin(
        &self,
        profile_id: &str,
        request: &AddSessionProfilePluginRequest,
    ) -> rt::Result<SessionProfileImportResponse> {
        self.post(&session_profile_routes::plugins(profile_id), request).await
    }
    /// The profile as a portable `.zip` (no secret values).
    pub async fn export_session_profile(&self, profile_id: &str) -> rt::Result<Vec<u8>> {
        self.request("GET", &session_profile_routes::export_profile(profile_id), None, BodyInit::None).await?.bytes().await
    }
    /// A new profile from an export `.zip`, streamed as the raw body.
    pub async fn import_session_profile(&self, name: &str, data: UploadData) -> rt::Result<ImportSessionProfileResponse> {
        self.post_bytes(session_profile_routes::IMPORT_PROFILE, &[("name", Some(name))], data).await
    }

    /// The `/events` WebSocket of this daemon. An error when `base_url` is no URL.
    pub fn events_url(&self) -> rt::Result<String> {
        let mut url = Url::parse(&self.base_url)?;
        url.set_protocol(if url.protocol() == "https:" { "wss:" } else { "ws:" });
        url.set_pathname("/events");
        Ok(url.to_string())
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> rt::Result<T> {
        self.request("GET", path, None, BodyInit::None).await?.json_as().await
    }

    async fn delete<T: DeserializeOwned>(&self, path: &str) -> rt::Result<T> {
        answer(self.request("DELETE", path, None, BodyInit::None).await?).await
    }

    async fn post<T: DeserializeOwned>(&self, path: &str, body: &impl Serialize) -> rt::Result<T> {
        self.send("POST", path, Some(rt::json::stringify(body))).await
    }

    /// A POST without a body.
    async fn post_empty<T: DeserializeOwned>(&self, path: &str) -> rt::Result<T> {
        self.send("POST", path, None).await
    }

    async fn put<T: DeserializeOwned>(&self, path: &str, body: &impl Serialize) -> rt::Result<T> {
        self.send("PUT", path, Some(rt::json::stringify(body))).await
    }

    /// `body` is JSON text already.
    async fn send<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<String>) -> rt::Result<T> {
        let content_type = body.is_some().then_some("application/json");
        answer(self.request(method, path, content_type, body.into()).await?).await
    }

    /// Raw-body POST for the upload routes: `data` goes on the wire as it is (nothing is base64'd) with the metadata as query
    /// parameters.
    async fn post_bytes<T: DeserializeOwned>(&self, path: &str, query: &[(&str, Option<&str>)], data: UploadData) -> rt::Result<T> {
        let params = UrlSearchParams::from_pairs(query.iter().filter_map(|(key, value)| value.map(|value| (*key, value))));
        let path = if params.is_empty() { path.to_owned() } else { format!("{path}?{params}") };
        self.request("POST", &path, Some("application/octet-stream"), data).await?.json_as().await
    }

    /// One request with the bearer; an error for a status outside 2xx.
    async fn request(&self, method: &str, path: &str, content_type: Option<&str>, body: BodyInit) -> rt::Result<Response> {
        let mut headers = Vec::new();
        if let Some(password) = self.password.as_deref().filter(|password| !password.is_empty()) {
            headers.push(("Authorization", format!("Bearer {password}")));
        }
        if let Some(content_type) = content_type {
            headers.push(("Content-Type", content_type.to_owned()));
        }
        // A GET is `fetch`'s default: it goes unnamed.
        let method = (method != "GET").then(|| method.to_owned());
        let init = RequestInit { method, headers: headers.into(), body, ..Default::default() };
        let response = (self.fetch_impl)(format!("{}{path}", self.base_url), init).await?;
        if !response.ok() {
            return Err(rt::Error::new(format!("Orquester API request failed: {} {}", response.status(), response.status_text())));
        }
        Ok(response)
    }
}

/// The response's JSON. A 204 No Content (e.g. `POST /api/accounts/:id/token`) has an empty body, which is no JSON: it reads as
/// `null`, where a method without a result takes anything.
async fn answer<T: DeserializeOwned>(response: Response) -> rt::Result<T> {
    if response.status() == 204 {
        return rt::json::from_value(Value::Null);
    }
    response.json_as().await
}

/// [`ToggleTodoItemRequest::item`]: TS `string | number`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TodoItemRef {
    /// The item's 1-based index among the list's task items.
    Index(f64),
    /// The item's exact text (trimmed, case-insensitive).
    Text(String),
}
impl Default for TodoItemRef {
    /// What a missing `item` reads as.
    fn default() -> Self {
        TodoItemRef::Text(String::new())
    }
}

/// The original successful reading of a stale account: TS `Pick<UsageAccount, "session" | "weekly" | "scopedWindows" | "asOf">`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageLastKnown {
    pub session: Option<UsageWindow>,
    pub weekly: Option<UsageWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scoped_windows: Option<Vec<ScopedUsageWindow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
}

#[cfg(test)]
#[path = "index_test.rs"]
mod index_test;
