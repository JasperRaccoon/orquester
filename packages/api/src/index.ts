export * from "./speech.ts";
import type { ClientConfig, DaemonConfig } from "@orquester/config";
import { workflowRoutes, type ProfileReferencesResponse, type WorkflowSessionOwner } from "./workflows/types.ts";
import type { KnowledgeSessionOwner } from "./knowledge.ts";
import type {
  AgentAdapterId,
  AgentChatGoalSummary,
  ChatBusySwitchState,
  BackgroundLiveness as AgentChatBackgroundLiveness,
  ChatLimitFailover,
  ChatUsageLimitState,
  CreateAgentChatSessionFields,
  DelegateView as AgentChatDelegateView,
  LatestTurnSummary as AgentChatLatestTurnSummary,
  ForkHandoffSummary,
  PendingMergeBack,
  ScheduledPromptView,
  ThreadForkStrategy,
  ThreadLineage,
  ThreadSessionStatus as AgentChatThreadSessionStatus
} from "./agent-chat/index.ts";

export type RuntimeMode = "desktop-local" | "desktop-remote" | "web-remote";

/**
 * Agent chat contracts (`docs/superpowers/specs/2026-09-21-agent-chat-gui-design.md`).
 *
 * One name collides: the chat design uses T3 Code's `RuntimeMode`, which means
 * the *permission* mode, while this module's `RuntimeMode` above means the
 * *client platform*. The local declaration wins here, so from `@orquester/api`
 * the permission mode is **`AgentRuntimeMode`**; importing from
 * `@orquester/api/agent-chat` gives you T3's spelling of both it and
 * everything else.
 */
import type {
  CreateDesktopRequest,
  DesktopAppSummary,
  DesktopHostStatus,
  DesktopSuggestionsResponse,
  DesktopSummary,
  DesktopWindowAction,
  LaunchAppRequest,
  UpdateDesktopRequest
} from "./desktops.ts";
import { desktopRoutes } from "./desktops.ts";
import {
  storageRoutes,
  type StorageDeleteRequest,
  type StorageDeleteResponse,
  type StorageRenameRequest,
  type StorageRenameResponse,
  type StorageScanRequest,
  type StorageStatusResponse,
  type StorageTreeResponse
} from "./storage.ts";
import {
  sessionProfileRoutes,
  type AddSessionProfilePluginRequest,
  type CopySessionProfileItemsRequest,
  type CreateSessionProfileItemRequest,
  type CreateSessionProfileRequest,
  type ImportSessionProfileFromGlobalRequest,
  type ImportSessionProfileResponse,
  type SessionProfileGlobalSourceResponse,
  type SessionProfileImportGitRequest,
  type SessionProfileImportResponse,
  type TakeSessionProfileImportRequest,
  type DeleteSessionProfileResponse,
  type DuplicateSessionProfileRequest,
  type SessionProfileDetail,
  type SessionProfileInstructionsResponse,
  type SessionProfileItemDetail,
  type SessionProfileListResponse,
  type SessionProfileMutationResponse,
  type SessionProfilePrepareStatusResponse,
  type UpdateSessionProfileItemRequest,
  type UpdateSessionProfileRequest
} from "./session-profiles.ts";
import type { AgentProfileAgentId, ProfileImportScanResponse } from "./agent-profile.ts";
import type { ProjectBoxInfo, ProjectLocationRequest } from "./boxes.ts";
import {
  machineRoutes,
  type MachineResponse,
  type MachinesResponse,
  type PairMachineOverSshRequest,
  type PairMachineOverSshResponse,
  type RemoveMachineResponse,
  type UpdateMachineRequest,
  type RestartMachineResponse,
  type WakeMachineResponse
} from "./machines.ts";
export * from "./agent-chat/index.ts";
export * from "./auth.ts";
export * from "./saved-prompts.ts";
export * from "./repo-identities.ts";
export * from "./forge-links.ts";
export * from "./terminal-stream.ts";
export * from "./changed-file-kind.ts";
export * from "./secret-files.ts";
export * from "./secrets.ts";
export * from "./agent-profile.ts";
export * from "./session-profiles.ts";
export * from "./storage.ts";
export * from "./prompt-variables.ts";
export * from "./workflows/index.ts";
export * from "./desktops.ts";
export * from "./plugins.ts";
export * from "./knowledge.ts";
export * from "./gpt-image.ts";
export * from "./devices.ts";
export * from "./boxes.ts";
export * from "./box-protocol.ts";
// Tailnet machines, agent SSH and the daemon's own Tailscale (spec 2026-11-22-tailnet-machines-and-agent-ssh-design.md).
export * from "./machines.ts";
export * from "./agent-ssh.ts";
export * from "./tailnet.ts";
// boxes: temporary boxes for agent chats (routes behind the box MCP tools).
export * from "./box-tools.ts";
export * from "./agent-tools.ts";
export * from "./connection.ts";
export * from "./self-update.ts";

export type {
  AgentChatBackgroundLiveness,
  AgentChatLatestTurnSummary,
  AgentChatThreadSessionStatus
};

export interface HealthResponse {
  ok: true;
  /** `ORQUESTER_SERVICE`; absent on daemons that predate it. */
  service?: string;
  /** The daemon's `ORQUESTER_PROTOCOL_VERSION`; absent on daemons that predate it. */
  protocol?: number;
}

export interface ServerInfoResponse {
  name: string;
  /** The running daemon's version (the repository's package.json); null when unreadable. Absent from older daemons. */
  version?: string | null;
  /** The git commit the daemon runs (full sha), read once at boot; null when unknown. Absent from older daemons. */
  commit?: string | null;
  dataDir: string;
  workspacesDir: string;
  /** The daemon's `ORQUESTER_PROTOCOL_VERSION`; absent on daemons that predate it. */
  protocol?: number;
  /** `commit` shortened to 12 characters for display (connection diagnostics); null when unknown. Absent on older daemons. */
  build?: string | null;
  /**
   * The build of the web app this daemon serves on this transport: the short commit its web build
   * wrote to the dist's `build-id` file, which equals the page's own build when the page is current.
   * Null when the transport serves no web app (the unix socket) or the dist has no valid `build-id`.
   * Absent on older daemons.
   */
  webBuild?: string | null;
  capabilities: {
    terminals: boolean;
    sessions: boolean;
    agents: boolean;
    docker: boolean;
  };
}

/**
 * A workspace is a top-level directory inside the daemon `workspacesDir`.
 * `(workspacesDir)/<name>` => workspace "name".
 */
export interface WorkspaceSummary {
  name: string;
  path: string;
  /** Every project directory on disk, archived ones included. */
  projectCount: number;
  /**
   * How many of `projectCount` are archived (and therefore filtered out of the
   * sidebar). Absent on older daemons = 0. Clients that render a count of
   * *visible* projects subtract this.
   */
  archivedProjectCount?: number;
  /**
   * Git account this workspace is bound to, from workspaces.json.
   * `null`/absent = no binding (default git identity). The UI resolves the id
   * to a label from its accounts store; this contract carries only the id.
   */
  gitAccountId?: string | null;
  /**
   * The bound git account's public identity (unified MCP design 2026-10-15 §5.5): label, login,
   * provider — never a key, key path or token. `null` with no binding (or an account that no
   * longer exists); absent from daemons that predate the field. Filled by joining `gitAccountId`
   * with the accounts store (`/api/accounts`); `list_projects` (Task 9) does the join.
   */
  gitAccount?: WorkspaceGitAccount | null;
  /** ISO creation timestamp from workspaces.json, when present. */
  createdAt?: string;
  /** Hidden from the sidebar lists (workspaces.json flag). Absent = false. */
  isArchived?: boolean;
}

/** A workspace's git identity as tools and lists may show it. */
export interface WorkspaceGitAccount {
  label: string;
  login: string;
  provider: GitProviderId;
}

/**
 * A project is a sub-directory of a workspace directory.
 * `(workspacesDir)/<workspace>/<name>` => project "name".
 */
export interface ProjectSummary {
  name: string;
  workspace: string;
  path: string;
  /** Hidden from the sidebar lists (workspaces.json flag). Absent = false. */
  isArchived?: boolean;
  /**
   * Opaque identity of the git repository the project is a checkout of: the
   * normalized `origin` URL when the repo has one, else the realpathed main
   * checkout root (a linked worktree resolves to its main repo) — so sibling
   * clones and worktrees of one repo share the value. Its last path segment is
   * the repo's display name. Absent when the project is not a git checkout,
   * detection failed, or the daemon predates the field.
   */
  repoId?: string;
  /**
   * Canonical key of the repo behind the checkout's `origin` remote — lowercased
   * `host/owner/repo`, host aliases folded (`repoKeyOf`). The sidebar groups by
   * it and repo identities (`repo-identities.ts`) are keyed by it. Absent when
   * the project has no parseable remote `origin` (not a git checkout, a
   * local-only repo, or an older daemon).
   */
  repoKey?: string;
  /** The remote's `owner/repo` in its original case — the repo group's default label. Set with `repoKey`. */
  repoName?: string;
  /**
   * The `origin` URL with any credentials removed (`stripUrlCredentials`), for a
   * fresh clone of the same repo. Set with `repoKey`.
   */
  cloneUrl?: string;
  /**
   * Only on the answer to a create-project request that cloned (`source: "clone"` /
   * `"create"`): the transport the clone went over, and a notice when it is not the one it
   * started on (the SSH key was refused, so it was cloned over HTTPS).
   */
  clone?: { transport: "ssh" | "https"; notice?: string };
  /**
   * Set when the project runs in a box (Ephemeral AI VMs plugin, spec
   * 2026-10-19 §8). Absent = this host. For a box project the repo fields above
   * come from the project's record, since the host directory is only a stub.
   */
  box?: ProjectBoxInfo;
}

/**
 * One entry of the daemon-owned recent-projects list (GET /api/projects/recent),
 * newest first. Server-side so every device sees the same list.
 */
export interface RecentProjectSummary {
  name: string;
  workspace: string;
  path: string;
  /** ISO timestamp of the most recent interaction. */
  lastInteractedAt: string;
  interactionCount: number;
  /**
   * Behind the archive curtain (the project is in its workspace's
   * `archivedProjects`, or the whole workspace is archived). Absent = false.
   */
  isArchived?: boolean;
}

/** Body of POST /api/projects/recent — marks one interaction with `path`. */
export interface MarkRecentProjectRequest {
  path: string;
}

export interface CreateWorkspaceRequest {
  name: string;
  /** Optional git account to bind. */
  gitAccountId?: string;
}

/**
 * Body for PUT /api/workspaces/:workspace. Update-shaped so future fields can
 * join without a new route; today only the archive flag is settable.
 */
export interface UpdateWorkspaceRequest {
  isArchived?: boolean;
}

/** Body for PUT /api/workspaces/:workspace/projects/:project. */
export interface UpdateProjectRequest {
  isArchived?: boolean;
}

/**
 * Body for PUT /api/config/daemon/protect-archived — the one daemon-config
 * field writable over remote HTTP (it guards a UI curtain, not daemon
 * security posture; see the spec).
 */
export interface SetProtectArchivedRequest {
  enabled: boolean;
}

/** Which git-hosting provider an account belongs to. */
export type GitProviderId = "github" | "bitbucket-cloud" | "bitbucket-server";

/**
 * Public view of a connected git account. Deliberately omits `keyPath`, the
 * provider `token`, and any private-key material — the daemon never returns
 * where/what the private key is, nor the token (only `repoAccess` reflects it).
 */
export interface AccountSummary {
  id: string;
  label: string;
  provider: GitProviderId;
  login: string;
  /** @deprecated mirror of `login` for stale clients. */
  githubLogin: string;
  /** Display host ("github.com", "bitbucket.org", or the DC host[:port]). */
  host: string;
  gitName: string;
  gitEmail: string;
  /** OpenSSH public key (safe to display/copy). */
  publicKey: string;
  /**
   * True when a provider token is persisted for this account (`!!account.token`),
   * enabling repo list/create. The token itself is never returned.
   */
  repoAccess: boolean;
  /** ISO expiry of the stored token, when the provider issues expiring tokens. */
  tokenExpiresAt?: string;
  /** DC manual key-upload pending; `manualKeyUrl` deep-links the paste page. */
  keyPending?: boolean;
  manualKeyUrl?: string;
  createdAt: string;
}

/**
 * Body for `POST /api/accounts`, discriminated on `provider` (optional and
 * defaulting to "github" so existing callers keep working unchanged).
 */
export type CreateAccountRequest =
  | { provider?: "github"; label: string; token: string }
  | {
      provider: "bitbucket-cloud";
      label: string;
      email: string;
      token: string;
      tokenExpiresAt?: string;
    }
  | {
      provider: "bitbucket-server";
      label: string;
      baseUrl: string;
      username: string;
      token: string;
      caCertPem?: string;
      tokenExpiresAt?: string;
    };

/** Result of `POST /api/accounts/:id/test` (an `ssh -T` probe against the account's provider). */
export interface AccountTestResult {
  ok: boolean;
  /** Provider login parsed from the SSH greeting, when ok. */
  login?: string;
  /** Human-readable detail (success greeting or failure reason). */
  message?: string;
}

/**
 * A repository the account can reach, as projected by
 * `GET /api/accounts/:id/repos`. Carries only what the create-project picker
 * needs; the clone prefers `sshUrl` (token never enters a clone URL/argv).
 */
export interface RepoSummary {
  /** "owner/name". */
  fullName: string;
  owner: string;
  name: string;
  private: boolean;
  /** SSH clone URL (provider-specific form). */
  sshUrl: string;
  /** HTTPS clone URL (fallback transport when SSH is unavailable). */
  httpsUrl?: string;
  defaultBranch: string;
  description: string | null;
}

/** An owner a repo can be created under (user, GitHub org, BB workspace/project). */
export interface OwnerSummary {
  id: string;
  label: string;
  kind: "user" | "org" | "workspace" | "project";
}

/**
 * Body for `POST /api/workspaces/:workspace/projects`. Discriminated on
 * `source`, which is OPTIONAL and defaults to "empty" so existing callers (the
 * "New Folder"/name-only path) keep working unchanged. Repo modes resolve the
 * git account from the workspace's `gitAccountId`.
 */
export type CreateProjectRequest = CreateProjectSource & {
  /** Where the project runs. Absent or `{ kind: "host" }` = this host (Ephemeral AI VMs spec §8.1). */
  location?: ProjectLocationRequest;
  // boxes: the Template tab's command for a project created in a box.
  /**
   * Box locations only: the Template tab's assembled scaffold command. On the
   * host the client types it into a setup terminal itself; for a box the daemon
   * types it into the box project's first terminal once setup is done (spec §8.2
   * step 5). Ignored for `{ kind: "host" }`.
   */
  templateCommand?: string;
};

export type CreateProjectSource =
  | { source?: "empty"; name: string }
  /**
   * `url`: full URL, `git@…`, or `owner/repo`; `name` overrides the dest dir. `ref` (optional)
   * checks out a branch, tag or commit sha after the clone (≤ 250 chars, no leading `-`, no
   * whitespace/control characters; 400 `INVALID_REF` otherwise). `unattended` (an automated
   * caller — a workflow's temporary project): the clone is bounded at 10 min and never prompts.
   */
  | { source: "clone"; url: string; name?: string; ref?: string; unattended?: boolean }
  | {
      source: "create";
      owner: string;
      name: string;
      visibility: "private" | "public";
      description?: string;
    };

/** A filesystem entry returned by the file browser. */
export interface FsEntry {
  name: string;
  path: string;
  kind: "dir" | "file";
  size: number;
}

export interface FsListResponse {
  path: string;
  /** Parent directory, or null at the filesystem root. */
  parent: string | null;
  entries: FsEntry[];
}

export interface FsReadResponse {
  path: string;
  content: string;
  size: number;
  /** True when the file was larger than the read cap and content is partial. */
  truncated: boolean;
}

/**
 * One project file returned by GET /api/fs/files (recursive listing for search/quick-open).
 * Gitignored files are left out unless the request sets `includeIgnored=1`.
 */
export interface FsProjectFile {
  /** Path relative to the searched root, using forward slashes. */
  path: string;
  size: number;
}

export interface FsFilesResponse {
  /** Absolute path of the searched root. */
  root: string;
  files: FsProjectFile[];
  /** True when the listing was capped (more files exist than returned). */
  truncated: boolean;
}

/** One match within a file (from GET /api/fs/search). */
export interface FsSearchMatch {
  /** 1-based line number. */
  line: number;
  /** The matched line, trimmed and capped to ~300 chars. */
  text: string;
  /** Match start char offset within `text`. */
  start: number;
  /** Match end char offset within `text`. */
  end: number;
  /** 0-based char offset of the match start within the FULL original line (for editor jumps). */
  column: number;
  /** Length of the match in chars. */
  matchLength: number;
}

/**
 * Parameters for GET /api/fs/search. Omitting every optional field reproduces the
 * pre-existing literal, case-insensitive, unfiltered search behavior.
 */
export interface FsSearchRequest {
  /** Absolute path of the root to search under. */
  path: string;
  /** The query text (literal, unless `regex` is set). */
  q: string;
  /** Match case exactly. Defaults to case-insensitive. */
  caseSensitive?: boolean;
  /** Require word boundaries around each match. */
  wholeWord?: boolean;
  /** Treat `q` as a regular expression (rg-backed only; rejected without ripgrep). */
  regex?: boolean;
  /** Comma-separated glob field limiting which files are searched. */
  include?: string;
  /** Comma-separated glob field excluding files from the search. */
  exclude?: string;
  /** Cap on total matches returned. */
  maxResults?: number;
  /** Search gitignored files too (`includeIgnored=1`). Defaults to hiding them. */
  includeIgnored?: boolean;
}

export interface FsSearchFileResult {
  /** Path relative to the searched root, using forward slashes. */
  path: string;
  size: number;
  matches: FsSearchMatch[];
  /** True when this file had more matches than returned. */
  truncated: boolean;
}

export interface FsSearchResponse {
  files: FsSearchFileResult[];
  totalMatches: number;
  /** True when the overall result limit was reached. */
  limitHit: boolean;
  /** Tool used to search (diagnostics). */
  tool: "rg" | "node";
}

/** One entry inside an archive (from GET /api/fs/archive). */
export interface ArchiveEntry {
  /** POSIX-separated path within the archive, e.g. "src/index.ts". */
  name: string;
  size: number;
  dir: boolean;
}

export interface FsArchiveResponse {
  /** False when no host tool can read this archive format. */
  supported: boolean;
  entries: ArchiveEntry[];
  /** True when the listing was capped (more entries exist than returned). */
  truncated: boolean;
  /** Tool used (diagnostics), e.g. "7z" | "bsdtar". */
  tool?: string;
  /** Why unsupported, when supported is false. */
  reason?: string;
}

/** One column of a parquet file (from GET /api/fs/parquet). */
export interface ParquetColumn {
  name: string;
  /** Human-readable type label, e.g. "INT64" | "STRING" | "TIMESTAMP" | "LIST". */
  type: string;
}

export interface FsParquetResponse {
  /** False when the file can't be parsed (corrupt, exotic codec). */
  supported: boolean;
  /** Total rows in the file (not the window). */
  rowCount: number;
  columns: ParquetColumn[];
  /** Window of rows, positional per `columns`. Values are JSON-safe. */
  rows: unknown[][];
  /** Echo of the effective (clamped) window offset. */
  offset: number;
  /** Why unsupported, when supported is false. */
  reason?: string;
}

export interface FsCreateRequest {
  path: string;
  kind: "file" | "dir";
}

export interface FsRenameRequest {
  /** Absolute path (under fsRoot) of the entry to rename. */
  path: string;
  /** New basename — a single segment, no separators. The parent dir is unchanged. */
  newName: string;
}

export interface FsWriteRequest {
  path: string;
  content: string;
}

/**
 * Largest single file accepted by `POST /api/fs/upload` and
 * `POST /api/sessions/:id/upload`. Shared so the clients' pre-flight skip and the
 * daemon's 413 agree. Both routes take the file as a RAW
 * `application/octet-stream` body (metadata in the query string) that the daemon
 * streams to disk, so this is a disk-space/UX guard, not a runtime limit — it
 * can be raised freely. (It must NOT go back to base64-in-JSON: that buffers
 * the body into one V8 string, capped at ~512 MiB, on both ends.)
 */
export const MAX_UPLOAD_BYTES = 500 * 1024 * 1024;

/** What a client may hand an upload method as the file bytes. */
export type UploadData = Blob | ArrayBuffer | Uint8Array<ArrayBuffer>;

/**
 * Query parameters of `POST /api/fs/upload`. The request body is the raw file
 * bytes (`Content-Type: application/octet-stream`).
 */
export interface FsUploadRequest {
  /** Absolute directory under fsRoot the upload lands in. */
  destDir: string;
  /** Path within the upload, POSIX-separated, e.g. "folder 1/folder 2/file_c.txt". */
  relativePath: string;
  /** Conflict policy when the target already exists. Default "error". */
  onConflict?: "error" | "overwrite" | "rename";
}

export interface FsUploadResponse {
  /** Absolute final path written (after any rename); "" when conflict is true. */
  path: string;
  /** Final basename actually written (differs from the source under "rename"). */
  name: string;
  /** Bytes written (0 when conflict is true). */
  size: number;
  /**
   * True when the write did NOT happen because the target — or an intermediate
   * path segment — already existed: either onConflict was "error" and the
   * target existed, OR a file occupies an intermediate directory in destDir or
   * relativePath (reported for ANY onConflict, since mkdir then fails). In this
   * case path is "" and size is 0; see conflictKind.
   */
  conflict?: boolean;
  /**
   * What already occupied the path (drives the type-clash message): `file` or
   * `dir` at the target itself (another name for the file can land), `parent`
   * a file where the path needs a folder (no name in that folder can; an older
   * daemon said `file`).
   */
  conflictKind?: "file" | "dir" | "parent";
}

/** Server-side file-browser capabilities (GET /api/fs/capabilities). */
export interface FsCapabilitiesResponse {
  /** True when the server can produce a folder zip (a zip tool is on PATH). */
  folderZip: boolean;
  /** Resolved zip tool basename for diagnostics ("bsdtar"|"zip"|"7z"|…), or null. */
  zipTool: string | null;
  // boxes: answered only for `?path=` inside a box project (the box's own tools, spec §8.7).
  /** The archive-listing tool the box has ("7z"|"bsdtar"|…), or null. */
  archiveTool?: string | null;
  /** Whether regex search works (ripgrep is in the box). */
  regexSearch?: boolean;
}

// Git — a project's git repo surfaced as a GitHub-Desktop-style tab. Stateless;
// the daemon shells out to `git` in the project dir (no PTY/session).

export type GitFileStatus =
  | "modified"
  | "added"
  | "deleted"
  | "renamed"
  | "copied"
  | "typechange"
  | "untracked"
  | "conflicted";

/** A changed file in the working tree / index. A file may be both staged and unstaged. */
export interface GitFileChange {
  path: string;
  status: GitFileStatus;
  /** Present in the index (will be committed). */
  staged: boolean;
  /** Has working-tree changes not yet staged. */
  unstaged: boolean;
  /** Original path for renames/copies. */
  oldPath?: string;
}

export interface GitStatusResponse {
  isRepo: boolean;
  /** Current branch name; null when detached or no commits yet. */
  branch: string | null;
  detached: boolean;
  /** Upstream ref, e.g. "origin/main"; null when none. */
  upstream: string | null;
  ahead: number;
  behind: number;
  /** ISO timestamp from .git/FETCH_HEAD mtime, or null if never fetched. */
  lastFetched: string | null;
  files: GitFileChange[];
}

export interface GitDiffResponse {
  /** Raw unified diff text (git diff / git show output, --no-color). Empty when no diff. */
  diff: string;
  binary: boolean;
}

/**
 * `GET /api/git/working-diff?path=&maxBytes=` — the project's uncommitted
 * changes as ONE patch (a saved prompt's `{diff}`). `isRepo:false` — never an
 * error — for a non-repo, like `/api/git/status`.
 */
export interface GitWorkingDiffResponse {
  isRepo: boolean;
  /**
   * Staged and unstaged changes against HEAD (`git diff HEAD`; against the
   * empty tree before the first commit), `--no-color --no-ext-diff`, cut at a
   * line boundary within `maxBytes`. `""` when the tree is clean.
   */
  diff: string;
  /** True when `diff` was cut. */
  truncated: boolean;
  /** Untracked, non-ignored files — not in the patch — repo-relative. */
  untracked: string[];
}

/** `maxBytes` when the query names none. */
export const GIT_WORKING_DIFF_DEFAULT_MAX_BYTES = 64 * 1024;
/** `maxBytes` is clamped to `[1, GIT_WORKING_DIFF_MAX_BYTES]`. */
export const GIT_WORKING_DIFF_MAX_BYTES = 512 * 1024;

export interface GitLogEntry {
  sha: string;
  shortSha: string;
  /** Parent SHAs (empty for a root commit, >1 for a merge). Drives the commit graph. */
  parents: string[];
  subject: string;
  body: string;
  authorName: string;
  authorEmail: string;
  /** ISO author date. */
  date: string;
  /** Decorations: branch/tag names on this commit, e.g. ["main", "origin/main", "v1.2"]. */
  refs: string[];
}

export interface GitCommitFile {
  path: string;
  oldPath?: string;
  status: GitFileStatus;
  additions: number;
  deletions: number;
  binary: boolean;
}

export interface GitCommitDetail {
  sha: string;
  shortSha: string;
  subject: string;
  body: string;
  authorName: string;
  authorEmail: string;
  date: string;
  files: GitCommitFile[];
}

export interface GitBranch {
  name: string;
  current: boolean;
  upstream?: string;
  /** Commits this branch has that its upstream doesn't (0 when no upstream). */
  ahead: number;
  /** Commits its upstream has that this branch doesn't (0 when no upstream). */
  behind: number;
}

export interface GitBranchesResponse {
  current: string | null;
  local: GitBranch[];
  /** Remote-tracking branch names, e.g. ["origin/main", "origin/dev"]. */
  remote: string[];
}

export interface GitCommitRequest {
  path: string;
  summary: string;
  description?: string;
}

/** Generic result for git mutations (stage/unstage/commit/discard/fetch/pull/push/checkout). */
export interface GitOpResult {
  ok: true;
  /** Combined stdout/stderr of the op (shown for fetch/pull/push), trimmed. */
  output?: string;
}

/**
 * One entry of `git stash list`. `index` is the position in that list, which is
 * also the only handle the API accepts: every stash mutation takes an index and
 * the daemon builds the `stash@{n}` ref itself (a client never names a raw ref).
 */
export interface GitStashEntry {
  index: number;
  /** Full SHA of the stash commit. */
  sha: string;
  /** Branch the stash was taken on ("" when git's subject didn't name one). */
  branch: string;
  /** The stash message ("WIP on …" reduced to its tail, or the custom -m text). */
  message: string;
  /** ISO author date of the stash commit. */
  date: string;
}

export interface GitStashCreateRequest {
  path: string;
  /** Custom stash message; omitted/blank → git's own "WIP on <branch>: …". */
  message?: string;
  /** Also stash untracked files (`git stash push -u`). */
  includeUntracked?: boolean;
}

export interface GitStashActionRequest {
  path: string;
  /** Position in `git stash list` — resolved to `stash@{index}` server-side. */
  index: number;
  /**
   * The `sha` this client saw at that position. Required: the list can shift
   * under a client (another client or a terminal stashing/dropping), and an
   * index-only Drop would then destroy a different, unrecoverable stash. The
   * daemon re-resolves `stash@{index}` and answers 409 unless it still is `sha`.
   */
  sha: string;
}

/**
 * Payload of the "project.git.changed" event (channel "projects"), pushed by the
 * daemon's scoped git watcher while at least one `/events?project=<path>` client
 * is subscribed to that project. Carries the fresh status so a subscriber can
 * apply it without a follow-up read.
 */
export interface GitStatusChangedPayload {
  /** The watched project directory (the daemon's resolved path). */
  path: string;
  status: GitStatusResponse;
}

// To-do lists — daemon-owned, synced checklists. One record per list; the checklist
// is GitHub task-list markdown in `body`. Scoped to a workspace (refKey = workspace
// name) or a project (refKey = project path). No PTY/session.

export type TodoScope = "workspace" | "project";

export interface TodoListRecord {
  id: string;
  name: string;            // free-form, renamable (NOT a filename)
  scope: TodoScope;
  refKey: string;          // workspace name (scope "workspace") | project path (scope "project")
  body: string;            // "- [ ] a\n- [x] b" ; "" when empty
  createdAt: string;       // ISO
  updatedAt: string;       // ISO (TodoListRecord timestamp)
}

export interface CreateTodoRequest {
  scope: TodoScope;
  refKey: string;
  name?: string;           // default "Untitled"
}

/** Patch: send only the fields you change. */
export interface UpdateTodoRequest {
  name?: string;
  body?: string;
}

/** `POST /api/todos/:id/toggle` — check or uncheck ONE task item of a list, atomically. */
export const todoToggleRoute = (id: string): string => `/api/todos/${encodeURIComponent(id)}/toggle`;

/**
 * `POST /api/todos/:id/toggle` body. The daemon edits that item's mark in the STORED body in one
 * step (no other write can land between its read and its write), so a toggle never overwrites a
 * concurrent edit. `item`: the item's 1-based index among the list's task items, or its exact text
 * (trimmed, case-insensitive). `checked`: the state to set; omitted flips it. Setting the state it
 * already has writes nothing. Refusals: 404 (no such list), 400 (no such / an ambiguous item),
 * `{code: "TODO_ERROR", message}` like the other todo routes.
 */
export interface ToggleTodoItemRequest {
  item: string | number;
  checked?: boolean;
}

/** `POST /api/todos/:id/toggle` answer: the item as matched, its state now, the list's whole body now. */
export interface ToggleTodoItemResponse {
  id: string;
  item: string;
  checked: boolean;
  body: string;
}

/** `/events` channel "todos"; type one of these. Payload is always a full TodoListRecord
 *  (for "todo.deleted" it is the record as it was at deletion — clients remove by id). */
export type TodoEventType = "todo.created" | "todo.updated" | "todo.deleted";

/** One quota window (0–100 % used) with its reset time (ISO 8601). */
export interface UsageWindow {
  percent: number;
  resetsAt?: string;
  /** Optional capacity fields when a multi-account source provides them. */
  used?: number;
  limit?: number;
  remaining?: number;
  /** The window's full length in minutes, when the provider states it (pace markers). */
  windowMinutes?: number;
}

/** A model-scoped quota window (e.g. the Fable weekly cap on Max plans),
 *  labeled with the provider's own display name for that scope. */
export interface ScopedUsageWindow extends UsageWindow {
  label: string;
}

/** Per sub-account quota for agents that pool multiple logins. */
export interface UsageAccount {
  id: string;
  label?: string;
  available: boolean;
  stale: boolean;
  plan?: string;
  session: UsageWindow | null;
  weekly: UsageWindow | null;
  /** Model-scoped weekly caps, when the source reports any (Claude: Fable). */
  scopedWindows?: ScopedUsageWindow[];
  asOf?: string;
  /** Original successful reading, for display only; never a current quota. */
  lastKnown?: Pick<UsageAccount, "session" | "weekly" | "scopedWindows" | "asOf">;
  loginExpiresAt?: string;
  needsReauth?: boolean;
}

export interface AgentUsage {
  id: string; // was "claude" | "codex"; opened up so new agents can report usage
  /** installed + logged in + at least one window present. */
  available: boolean;
  /** data known but the token/log is expired/old (last-known shown greyed). */
  stale: boolean;
  /** e.g. "Max 20x", "Pro". */
  plan?: string;
  /** rolling 5-hour window (aggregate when multi-account). */
  session: UsageWindow | null;
  weekly: UsageWindow | null;
  /** Model-scoped weekly caps, when the source reports any (Claude: Fable). */
  scopedWindows?: ScopedUsageWindow[];
  /** ISO time the reading was actually obtained (for an honest "as of"). */
  asOf?: string;
  lastKnown?: UsageAccount["lastKnown"];
  loginExpiresAt?: string;
  needsReauth?: boolean;
  /** Per-account breakdown when the agent pools multiple accounts. */
  accounts?: UsageAccount[];
  /** The System (daemon-home) login's own reading when managed accounts exist.
   *  It participates in the worst-account aggregate, so the panel must be able
   *  to show it — otherwise the head numbers can exceed every visible row. */
  system?: UsageAccount;
  /** How the top-level session/weekly windows were aggregated. */
  aggregate?: {
    strategy: "equal-weight" | "capacity-weighted" | "source-provided" | "worst-account";
    accountCount: number;
    staleAccountCount?: number;
  };
}

export interface UsageResponse {
  /** Only logged-in agents; empty ⇒ the widget hides. Freshness lives on each
   *  agent's `asOf`; there is deliberately no top-level poll timestamp. */
  agents: AgentUsage[];
}

export type UsageEventType = "usage.changed";

export interface UsageTokenRow {
  agent: string;
  model: string;
  day: string;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  /** 1h-TTL subset of cacheWriteTokens (bills at 2x input instead of 1.25x).
   *  Optional: absent in cache files persisted before this field existed. */
  cacheWrite1hTokens?: number;
  costUsd: number | null;
  /** Per-class share of costUsd (cache = reads + writes). Optional: absent in
   *  cache files persisted before this field existed; null for unpriced models. */
  costBreakdown?: { input: number; output: number; cache: number } | null;
  costSource: "api_equivalent";
}
export interface UsageTokensResponse {
  rows: UsageTokenRow[];
  asOf: string;
}

/**
 * `GET /api/usage/chat-threads?agent=<adapter>`: what one agent's Orquester agent-chat threads
 * recorded per settled turn — the provider-REPORTED cost and tokens — summed per UTC day and model,
 * read from the threads' own event logs (closed chats included). Only Orquester's chats: the
 * agent's use outside Orquester is not in it (`scope`). For agents with no transcript scanner
 * (Grok); additive — an older daemon answers 404.
 */
export interface ChatThreadUsageRow {
  day: string;
  model: string;
  /** Settled turns counted. */
  turns: number;
  /** Turns whose provider reported a cost (the rest add tokens only). */
  costedTurns: number;
  /** Input tokens, cached ones included (the adapters' convention). */
  inputTokens: number;
  outputTokens: number;
  cachedInputTokens: number;
  /** The sum of the reported costs; null when no turn of the row reported one. */
  costUsd: number | null;
}
export interface ChatThreadUsageResponse {
  agent: string;
  scope: "orquester-chats";
  rows: ChatThreadUsageRow[];
  asOf: string;
  /** Log lines too long to read (over 4 MiB) that were skipped; absent when none. */
  skippedLines?: number;
}

// --- Usage history (the Usage view) -----------------------------------------
// `GET /api/usage/history?range=24h|<N>d&tz=<IANA>[&refresh=1]`: token use and its
// API-equivalent cost from the daemon's hourly ledger, grouped into periods (local
// days, or UTC hours for 24h). Additive: an older daemon answers 404.

/** A request's service tier: Claude fast mode and Codex priority are `fast`. */
export type UsageSpeed = "standard" | "fast" | "ultrafast";
/** USD per 1,000,000 tokens. Omitted cache rates fall back (see the pricing module). */
export interface UsageModelRates {
  input: number;
  output: number;
  cacheRead?: number;
  cacheWrite5m?: number;
  cacheWrite1h?: number;
}
/** Token sums. `input` is uncached input; `cacheWrite` includes its `cacheWrite1h`
 *  subset; `output` includes `reasoning`. Processed = input + cacheRead + cacheWrite + output. */
export interface UsageTokenTotals {
  input: number;
  cacheRead: number;
  cacheWrite: number;
  cacheWrite1h: number;
  output: number;
  reasoning: number;
}
/** USD split of an estimated cost. */
export interface UsageCostParts {
  input: number;
  cacheRead: number;
  cacheWrite: number;
  output: number;
}
/** `estimated`: priced from tokens (built-in or user rates); `reported`: the provider's
 *  own per-turn cost; `unpriced`: no known price — unknown, not zero. */
export type UsageCostSource = "estimated" | "reported" | "unpriced";
/** One (period, agent, model, speed) cell. `model` is after the user's "map to" aliases. */
export interface UsageHistoryBucket {
  /** Index into {@link UsageHistoryResponse.periods}. */
  period: number;
  agent: string;
  model: string;
  speed: UsageSpeed;
  tokens: UsageTokenTotals;
  requests: number;
  /** Null when no part of the cell has a price. */
  costUsd: number | null;
  /** Split of an estimated cost; null for reported or unpriced cells. */
  cost: UsageCostParts | null;
  costSource: UsageCostSource;
  /** cacheRead × (input rate − cache-read rate); 0 when unpriced or reported. */
  cacheSavingsUsd: number;
  /** Processed tokens with no price (excluded from cost). */
  unpricedTokens: number;
  /** For an estimated fast/ultrafast cell: what the same tokens cost at standard rates
   *  (the premium is costUsd − standardCostUsd). Absent otherwise. */
  standardCostUsd?: number;
}
/** One (project, agent, model) over the whole range. `project` is "<workspace>/<project>",
 *  or "" for use outside the workspaces root. */
export interface UsageHistoryProjectBucket {
  project: string;
  agent: string;
  model: string;
  tokens: UsageTokenTotals;
  requests: number;
  costUsd: number | null;
  unpricedTokens: number;
}
/** Distinct sessions active in the range (a session spanning days counts once). */
export interface UsageHistorySessions {
  total: number;
  byAgent: Record<string, number>;
  /** Keyed `${agent}:${model}`. */
  byModel: Record<string, number>;
  /** Keyed by project ("" = outside the workspaces root). */
  byProject: Record<string, number>;
  /** Keyed `${agent}:${project}`: a session belongs to one agent, so summing the visible
   *  agents' entries of a project is exact when some agents are filtered out. */
  byProjectAgent: Record<string, number>;
}
/** Where an agent's usage comes from and how far back it reaches. */
export interface UsageHistorySource {
  agent: string;
  /** `orquester-chats`: only chats run in Orquester (Grok, OpenCode). */
  scope: "transcripts" | "orquester-chats";
  /** Oldest recorded hour for this agent (ISO), or null when none. */
  oldestAt: string | null;
}
export interface UsageHistoryResponse {
  /** As requested: "24h" or "<N>d" (1 ≤ N ≤ 90). */
  range: string;
  resolution: "hour" | "day";
  /** The zone periods were cut in (UTC when the requested zone was invalid). */
  timeZone: string;
  /** Window bounds, ISO instants: inclusive start, exclusive end. */
  since: string;
  until: string;
  /** Oldest first: "YYYY-MM-DD" days, or ISO hour starts. Zero-activity periods included. */
  periods: string[];
  buckets: UsageHistoryBucket[];
  projectBuckets: UsageHistoryProjectBucket[];
  sessions: UsageHistorySessions;
  sources: UsageHistorySource[];
  /** When this daemon started keeping its usage ledger (ISO), or null before the first write. */
  recordedSince: string | null;
  /** The first transcript scan since the daemon started is still running: totals may grow. */
  scanning: boolean;
  asOf: string;
  costSource: "api_equivalent";
}

/** `GET/PUT /api/usage/prices`: the connected daemon's model prices. */
export interface UsagePriceModelInfo {
  agent: string;
  model: string;
  status: "override" | "alias" | "builtin" | "reported" | "unpriced";
  /** The built-in table key the model resolves to, or null. */
  pricingKey: string | null;
  /** The model this one is counted as ("map to"), or null. */
  aliasOf: string | null;
  /** Processed tokens over the last 90 days. */
  tokens: number;
}
export interface UsageBuiltinPrice {
  model: string;
  rates: UsageModelRates;
  fast?: UsageModelRates;
  ultrafast?: UsageModelRates;
}
export interface UsagePricesResponse {
  currency: "USD";
  unit: "per_million_tokens";
  builtin: UsageBuiltinPrice[];
  overrides: Record<string, UsageModelRates>;
  aliases: Record<string, string>;
  /** Every model in the ledger's last 90 days, processed tokens desc. */
  seenModels: UsagePriceModelInfo[];
}
/** Only the models named change; `null` removes an override or mapping. */
export interface UsagePricesPatch {
  overrides?: Record<string, UsageModelRates | null>;
  aliases?: Record<string, string | null>;
}

/** One auto-mode check of the Claude subagent prompt-cache lifetime. */
export interface SubagentCacheTtlCheck {
  at: string;
  /** `hold`: within the margin, the previous choice stayed. `insufficient`: too few requests to judge. */
  outcome: "1h" | "5m" | "hold" | "insufficient";
  /** Subagent requests looked at, over the trailing `windowDays`. */
  requests: number;
  windowDays: number;
  /** Estimated cache cost of 1h relative to 5m, in percent; null when not judged. */
  changePct: number | null;
}
/** `GET /api/usage/subagent-cache-ttl`: the `claudeSubagentCacheTtl` pref as it applies right now. */
export interface SubagentCacheTtlStatus {
  mode: "auto" | "1h" | "5m";
  /** What the next Claude launch gets. */
  ttl: "1h" | "5m";
  /** Auto's last check; null before the first one. */
  lastCheck: SubagentCacheTtlCheck | null;
  /** When auto checks again; null in a fixed mode or before the first check. */
  nextCheckAt: string | null;
}

// Web Push — the PWA subscribes browsers to attention pushes that fire when an
// agent session rings the terminal bell. The daemon owns a VAPID keypair; only
// the public key ever crosses the wire (the private key stays in push.json).

export interface PushInfoResponse {
  supported: boolean;
  vapidPublicKey: string;
  subscriptionCount: number;
}

export interface PushSubscriptionKeys {
  p256dh: string;
  auth: string;
}

export interface PushSubscribeRequest {
  endpoint: string;
  keys: PushSubscriptionKeys;
  userAgent?: string;
}

export interface PushUnsubscribeRequest {
  endpoint: string;
}

export interface PushTestResponse {
  sent: number;
}

/** `notify_user` caps (unified MCP design 2026-10-15 §4.1). */
export const PUSH_NOTIFY_TITLE_MAX_CHARS = 120;
export const PUSH_NOTIFY_BODY_MAX_CHARS = 300;

/**
 * `POST /api/push/notify` — an agent's Web Push to the user's devices (`notify_user`), deep-linked
 * to `sessionId` (payload `tag: session-<id>`) when given. Rate-limited by the daemon (1 per chat
 * per 5 min; 1 per external credential per minute → 429). No push carries an action button.
 */
export interface PushNotifyRequest {
  title: string;
  body?: string;
  /** The chat to open on click; also the push's tag (`session-<id>`). */
  sessionId?: string;
}

/** `sent`: devices the push reached (0 when push is unsupported or nobody subscribed). */
export interface PushNotifyResponse {
  sent: number;
}

/**
 * Every push the daemon sends to Web Push subscribers is also published on the event bus (channel
 * {@link PUSH_CHANNEL}, type {@link PUSH_NOTIFICATION_EVENT_TYPE}), after the same debounce and rate
 * limits, so a client that notifies on its own (the desktop app) shows exactly what a phone would.
 */
export const PUSH_CHANNEL = "push";
export const PUSH_NOTIFICATION_EVENT_TYPE = "push.notification";

/** Which push it is: a terminal bell, a structural agent state, an approval card, `notify_user`, or a workflow run. */
export type PushNotificationKind =
  | "attention"
  | "needs-input"
  | "finished"
  | "plan-ready"
  | "approval"
  | "agent"
  | "workflow";

/** Payload of `push.notification`: the Web Push payload's text and deep link, plus its kind. */
export interface PushNotificationEvent {
  kind: PushNotificationKind;
  title: string;
  body: string;
  /** Replaces an earlier notification with the same tag (`session-<id>`, `workflow-<id>`, `orquester-agent`). */
  tag: string;
  /** The session to open on click. */
  sessionId?: string;
  /** The workflow run to open on click (`kind: "workflow"`). */
  workflowId?: string;
  runId?: string;
  /** A gate waiting for the person (`kind: "workflow"`, spec 2026-11-10 §6.4): the run opens with this gate selected. */
  gateId?: string;
}

// Daemon-pointing MCP servers (unified MCP design 2026-10-15 §12.1): MCP servers in an agent
// CLI's config that reach THIS daemon's full-trust `/mcp` — denied inside every Orquester chat.

/**
 * `GET [?projectPath=<abs>[&cwd=<abs>]]` → {@link DaemonMcpServersResponse}. Both transports, bearer
 * on HTTP. Without `projectPath`: every project's configs (the panel's view); with it, that
 * project's — and with `cwd` (a directory inside it), every directory's from the project down to
 * `cwd` (what a chat started there loads). Each project-scope server names the directory whose
 * config holds it as its `projectPath`.
 */
export const AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE = "/api/agent-profile/daemon-mcp-servers";

/**
 * Why a server is flagged: its headers carry a bearer this daemon accepts (`bearer`), its URL
 * resolves to this daemon's `/mcp` (`url`), or it is named `orquester` without being Orquester's
 * own (`name`).
 */
export type DaemonPointingReason = "bearer" | "url" | "name";

/** One flagged server. Never its bearer, headers or env values. */
export interface DaemonPointingServer {
  agent: AgentProfileAgentId;
  /** The account home whose config holds it: `"system"` or a managed account id. */
  home: string;
  /** `user`: the CLI's user config in that home; `project`: a project-level config. */
  scope: "user" | "project";
  /** `scope: "project"`: the project (or, for a `cwd` read, the directory inside it) whose config holds it. */
  projectPath?: string;
  /** The server's name as the CLI knows it (what a deny rule names). */
  name: string;
  reason: DaemonPointingReason;
  /**
   * `true` when EVERY home of `agent` loads it, whatever `home` says. Grok inherits the user's system
   * `~/.claude.json` servers, and a managed Grok account sets only `GROK_HOME`, so those servers are
   * reported under `grok` with this flag and must be denied in every Grok chat. Absent: only `home`
   * loads it. Additive: an older reader ignores it.
   */
  allHomes?: true;
  /**
   * A Codex project-level server: the Codex homes (`"system"` or account ids) that load it — Codex
   * reads a project's `.codex/config.toml` only where that home trusts the directory. Absent: every
   * home of `agent` loads it. Display only: chats deny it in every home (a denial of a server Codex
   * did not load is harmless). Additive: an older reader ignores it.
   */
  loadedByHomes?: string[];
}

export interface DaemonMcpServersResponse {
  servers: DaemonPointingServer[];
}

/** Public auth metadata for the HTTP transport (no secrets). Sign in at `authRoutes.login`. */
export interface AuthInfoResponse {
  authRequired: boolean;
  /**
   * Whether the credential also needs a username (UI hint; shows the username
   * field). True when auth is required. The username itself is never returned.
   */
  requiresUsername: boolean;
}

// Registry — shells & agents share the same shape.

/**
 * `"agent-chat"` is a SESSION kind, never a catalog kind: no `REGISTRY` entry
 * carries it. An agent-chat tab still names an agent entry through `refId`,
 * and that entry's `chat.adapter` (see `@orquester/registry`) picks the
 * adapter. Agent chat design spec §5.2/§5.3, §7.1.
 */
export type RegistryKind =
  | "shell"
  | "agent"
  | "agent-chat"
  | "ide"
  | "file-explorer"
  | "browser";

/** Kinds that own a persistent session (a PTY, or an agent-host thread). */
export type SessionKind = Extract<RegistryKind, "shell" | "agent" | "agent-chat">;

/** Kinds whose session is a real PTY the terminal surfaces can attach to. */
export type PtySessionKind = Extract<SessionKind, "shell" | "agent">;

/** Kinds the "Open in…" menu can launch (fire-and-forget, with a path). */
export type OpenKind = Extract<RegistryKind, "ide" | "file-explorer" | "browser">;

/** Lifecycle of a daemon-managed install/update for an agent. */
export type RegistryInstallState = "idle" | "installing" | "error";

export interface RegistryEntry {
  id: string;
  name: string;
  kind: RegistryKind;
  /** Candidate binaries (names and/or absolute install paths); first found wins (cached). */
  bin: string[];
  /** Extra args passed to the resolved bin when a session is launched (e.g. ["--d"]). */
  args?: string[];
  /** Launch the resolved bin as a child of a real shell instead of execing it directly. */
  launchViaShell?: boolean;
  /** Extra environment variables set on the session process when launched. */
  env?: Record<string, string>;
  /** True only when a candidate bin resolved. */
  enabled: boolean;
  /** Absolute path of the resolved bin, when found. */
  resolvedBin?: string;
  /** Flag to print a version (agents only), e.g. "--version". */
  versionFlag?: string;
  /** Installed version, detected by running the version flag at startup (cached). */
  version?: string;
  /** Shell command to install the bin (agents only). */
  installCmd?: string;
  /** Shell command to update the bin (agents only). */
  updateCmd?: string;
  /** Live install/update status (daemon-managed, streamed over events). */
  installState: RegistryInstallState;
  /** Captured output when `installState === "error"`. */
  installError?: string;
  /**
   * Agent-chat adapter this entry opens a chat tab with (chat design spec
   * §5.3), mirrored from the static catalog. **An agent row without `chat` cannot
   * open a chat tab** — that is the whole gate the launch flow reads.
   */
  chat?: { adapter: AgentAdapterId };
}

export interface RegistryResponse {
  shells: RegistryEntry[];
  agents: RegistryEntry[];
  ides: RegistryEntry[];
  fileExplorers: RegistryEntry[];
  browsers: RegistryEntry[];
}

export interface RegistryActionResult {
  ok: boolean;
  exitCode: number;
  output: string;
}

// Project scaffold templates — a static catalog whose commands the CLIENT types
// into a fresh terminal tab (never executed daemon-side), plus per-host
// availability the daemon computes by probing `requires` against PATH.

export interface ProjectTemplateOptionSummary {
  id: string;
  label: string;
  /** Appended when on. Empty string = append nothing (the CLI's own default). */
  flagOn: string;
  /** Appended when off. Empty string = append nothing. */
  flagOff: string;
  defaultOn: boolean;
}

export interface ProjectTemplateVariantSummary {
  id: string;
  name: string;
  /** Opaque icon id; the client owns the id → mark mapping. */
  icon: string;
  /** Base command, before the option flags are appended. */
  command: string;
  options: ProjectTemplateOptionSummary[];
}

export interface ProjectTemplateSummary {
  id: string;
  name: string;
  category: string;
  icon: string;
  /** Bins this template needs on the daemon host's PATH. */
  requires: string[];
  variants: ProjectTemplateVariantSummary[];
  /** True when every `requires` bin resolved on the daemon host. */
  available: boolean;
  /** The subset of `requires` that did not resolve (named in the UI's disabled hint). */
  missing: string[];
}

export interface ProjectTemplatesResponse {
  templates: ProjectTemplateSummary[];
}

/**
 * One past conversation of one agent, scoped to a project. Read out of each
 * CLI's own on-disk history (formats differ wildly), normalized to this shape
 * so the UI can offer "resume" uniformly. `id` is what the agent's resume flag
 * takes.
 */
export interface AgentConversationSummary {
  id: string;
  /** Registry entry id of the agent that owns this conversation (e.g. "claude"). */
  agentRefId: string;
  /** One-line label: the agent's own title where it has one, else the first user message. */
  title: string;
  /** Optional longer blurb, when the agent stores one separately from the title. */
  preview?: string;
  /** ISO-8601; the agent's own last-activity field, or the transcript's mtime. */
  updatedAt: string;
  /**
   * Which home dir the transcript was read out of. "system" is the daemon's own
   * HOME, "account" a managed agent-account home. Resuming a row under a DIFFERENT home just
   * gives the agent an id it has never seen, so this is what a client needs to
   * relaunch under the home that owns the conversation.
   */
  home?: AgentConversationHome;
  /** Managed agent-account id — set only when `home` is "account". */
  accountId?: string;
}

export type AgentConversationHome = "system" | "account";

export interface AgentConversationsResponse {
  /** Newest first, across every agent. */
  conversations: AgentConversationSummary[];
}

export interface OpenRequest {
  /** Registry entry id of an ide/file-explorer/browser target. */
  targetId: string;
  /** Absolute path to open (a project folder). */
  path: string;
}

export interface OpenResult {
  ok: boolean;
  message?: string;
}

// Sessions — a live PTY (shell or agent) owned by the daemon. Open sessions
// for a project are that project's tabs; they outlive client disconnects.

export type SessionStatus = "running" | "exited";

/** Coarse liveness of a session, derived by the daemon (single source of truth). */
export type SessionActivityState = "working" | "waiting" | "idle";

/**
 * Why the session wants the user's eyes. "bell" = terminal BEL with no
 * structural hook info; "needs-input"/"finished" come from agent hooks.
 */
export type SessionAttention = "bell" | "needs-input" | "finished";

export interface SessionActivity {
  state: SessionActivityState;
  attention: SessionAttention | null;
  /** ISO timestamp of the last PTY output, null before first output. */
  lastOutputAt: string | null;
  /**
   * ISO timestamp `attention` was raised, null while it is clear. Optional so
   * pre-field payloads (and hand-built fixtures) still typecheck; the daemon
   * always emits it.
   */
  needsAttentionAt?: string | null;
}

/** Payload of the "session.activity" event (channel "sessions"). */
export interface SessionActivityEvent {
  id: string;
  activity: SessionActivity;
}

/** Agents whose managed hooks report structural status to the daemon. */
export type AgentEventSource = "claude" | "codex" | "opencode" | "grok";

/** Body of POST /api/sessions/:id/agent-event (unix-socket transport only). */
export interface AgentEventRequest {
  source: AgentEventSource;
  event: string;
  payload?: unknown;
}

export type AgentAccountAgent = "claude" | "codex" | "grok";

export interface AgentAccount {
  id: string;
  agent: AgentAccountAgent;
  label: string;
  email: string | null;
  plan: string | null;
  needsReauth: boolean;
  /** Known login expiry (ISO), distinct from an automatically renewed access token. */
  loginExpiresAt?: string;
  createdAt: string;
  importedAt: string;
}

export interface AgentAccountsResponse {
  accounts: AgentAccount[];
  defaults: { claude: string | null; codex: string | null; grok: string | null };
}

export interface ImportAgentAccountRequest {
  content?: string;
  from?: string;
  /**
   * Import from a well-known credential file on the daemon host instead of an
   * upload: `"grok"` reads `$GROK_HOME/auth.json` (else `~/.grok/auth.json`) —
   * the file a terminal `grok login` writes. Unlike `from` (arbitrary path,
   * unix-socket-only) this is a fixed server-side path, so it is allowed on the
   * remote transport; no credential material crosses the wire either way.
   */
  fromSystem?: "grok";
  label?: string;
}

export interface SetAgentAccountDefaultsRequest {
  claude?: string | null;
  codex?: string | null;
  grok?: string | null;
}

export type AgentAccountsEventType =
  | "agent-accounts.changed"
  | "grok-link.changed"
  | "codex-link.changed"
  | "claude-link.changed";

/**
 * The in-flight device-code prompt of a Grok or Codex account link.
 * `url`/`userCode` are user-facing by design (the user must visit and type
 * them) — not secrets. In-memory on the daemon: it dies with a restart.
 */
/** The agents whose accounts link with a device code. */
export type DeviceLinkAgent = "grok" | "codex";

export interface DeviceLink {
  url: string;
  userCode: string;
  expiresAt: string;
}

/**
 * A device-code account link as the daemon reports it (`GET
 * /api/agent-accounts/{grok,codex}/link`, and the `grok-link.changed` /
 * `codex-link.changed` event on the agent-accounts channel). `lastError` is
 * the verdict of the most recent failed or expired attempt, cleared when a new
 * one starts or one succeeds. A granted link becomes a managed account
 * (`agent-accounts.changed`).
 */
export interface DeviceLinkStatus {
  state: "idle" | "linking";
  link: DeviceLink | null;
  lastError: string | null;
}

/**
 * The in-flight Claude sign-in: the Claude.ai authorize URL to open. The page
 * it ends on shows a code to paste back. In-memory on the daemon.
 */
export interface ClaudeOAuthLink {
  url: string;
  expiresAt: string;
}

/**
 * The Claude sign-in as the daemon reports it (`GET
 * /api/agent-accounts/claude/link`, and `claude-link.changed` on the
 * agent-accounts channel). `lastError` as for `DeviceLinkStatus`.
 */
export interface ClaudeOAuthLinkStatus {
  state: "idle" | "linking";
  link: ClaudeOAuthLink | null;
  lastError: string | null;
}

/** `POST /api/agent-accounts/claude/link/code`: the pasted `code#state`. */
export interface SubmitClaudeOAuthCodeRequest {
  code: string;
}

/**
 * Sentinel `accountId` on a create-session request meaning "explicit System /
 * host identity" — resolve to no managed account even when a per-agent default
 * is set. Distinct from an OMITTED accountId, which resolves to the default.
 * Managed account ids are UUIDs, so this can never collide with a real one.
 */
export const SYSTEM_ACCOUNT_ID = "system";

/** `SessionSummary.owner` / `CreateSessionRequest.owner`: what started a session Orquester owns. */
export type SessionOwner = WorkflowSessionOwner | KnowledgeSessionOwner;

export interface SessionSummary {
  id: string;
  kind: RegistryKind;
  /** Registry entry id this session was launched from (e.g. "bash", "claude"). */
  refId: string;
  /** Managed agent account this session was launched under, if any. */
  accountId?: string;
  title: string;
  /** Project the tab belongs to ("" = not bound to a project). */
  projectPath: string;
  cwd: string;
  cols: number;
  rows: number;
  status: SessionStatus;
  exitCode?: number;
  /** Per-project tab sort key (ascending); assigned by the daemon. */
  order: number;
  createdAt: string;
  /** Live activity snapshot; absent in persisted indexes and for exited sessions. */
  activity?: SessionActivity;
  /**
   * Chat design spec §5.2 migration: a `kind: "agent"` tab reattached from a
   * record written before agent tabs became chat tabs. It keeps working as a
   * terminal until the user closes it and the UI tags it "legacy terminal".
   * Set only by `reattach()`; a fresh agent launch can no longer produce one.
   */
  legacyAgentTerminal?: boolean;
  /** boxes: the box this terminal's shell runs in (Ephemeral AI VMs spec §8.8); absent = this host. */
  boxId?: string;

  // --- agent chat (kind "agent-chat") -------------------------------------
  // The seven derived fields of the chat design spec §6.4 / §7.1 (and the
  // goals spec §4.7 for `goal`), so the tab strip, Attention Center, command
  // palette and push gate render a chat tab's status without opening a thread
  // stream. This list is the contract those surfaces read; no surface may
  // invent a name for one of them. Absent for every other kind and for
  // persisted records.

  /** A tool/command approval is open and needs a decision. */
  hasPendingApprovals?: boolean;
  /** A structured question is open. Separate from approvals: different UI, different push copy. */
  hasPendingUserInput?: boolean;
  /** A plan proposal is on screen and not yet implemented. */
  hasActionableProposedPlan?: boolean;
  /**
   * Native background work alive after the turn settled: "working" while any
   * agent work is live, "monitoring" when watch loops and background shells
   * are the only live work, null otherwise. Never persisted.
   */
  backgroundLiveness?: AgentChatBackgroundLiveness | null;
  /** The thread's latest turn, for the activity ladder and the unread stamp. */
  latestTurn?: AgentChatLatestTurnSummary | null;
  /** The session status from the thread head (§5.1). */
  chatSessionStatus?: AgentChatThreadSessionStatus;
  /**
   * The thread's unfinished goal — objective, status and whether the provider
   * keeps starting turns for it — or null when it has none (goals §4.7).
   */
  goal?: AgentChatGoalSummary | null;
  /**
   * Delegated children only (lineage relation `delegate`): the model the child runs and its
   * latest progress or result, cut short, for the parent's subagent strip and roster. `null`
   * when it has none — a client merges summaries field-wise — and absent from an older daemon.
   */
  delegateView?: AgentChatDelegateView | null;
  /**
   * Set when Orquester itself started this session: an automated workflow run (workflows spec
   * §5.10: the tab shows a Workflow chip linking to the run, and the workflow tab sweeper may close
   * it) or the Knowledge Graph plugin's indexer (a worker chat, never shown in the sidebar). Narrow
   * on `owner.kind`; a client must ignore a kind it does not know.
   */
  owner?: SessionOwner;
  /**
   * Agent-chat tabs only: the thread this one was forked from or delegated by (spec 2026-10-14
   * §6). Persisted on the tab record; a parent's children are the tabs naming it here.
   */
  lineage?: ThreadLineage;
  /**
   * Agent-chat tabs only, never persisted: the merges this tab sent that its parent has not
   * taken yet, and those addressed to it (spec 2026-10-14 §6). Absent when there are none.
   */
  pendingMerges?: PendingMergeBack[];
  /**
   * Agent-chat tabs only: the agent host has not created this tab's thread yet — its create
   * or fork is in flight, or a fork's answer was lost and the daemon has not reconciled it.
   * A client shows such a tab as starting, never as a chat that no longer exists, even when
   * its stream answers `THREAD_NOT_FOUND`. Cleared with an explicit `false` in a
   * `session.updated` once the host has the thread (a client merges summaries field-wise).
   */
  chatPending?: boolean;
  /**
   * Agent-chat tabs only: the Agent Profile the chat launches with (spec 2026-10-18), or `null`
   * for Global. Always present on a chat tab's summary — `null` rather than absent, because a
   * client merges summaries field-wise and a switch back to Global must clear what it held.
   * Read it through a sanitizer: an older daemon omits it (= unknown, treat as Global).
   */
  profileId?: string | null;
  /**
   * Agent-chat tabs only: the chat hit its account's usage limit and has not resumed — the reset,
   * the account, and where the automatic resume stands (`usage-limit.ts`). `null` once it resumed
   * or the user sent a message: cleared with an explicit `null`, never by dropping the key (a
   * client merges summaries field-wise). Absent from an older daemon (= not limited).
   */
  usageLimit?: ChatUsageLimitState | null;
  /**
   * Agent-chat tabs only: the chat was moved to another account after a usage limit, until the
   * user dismisses the notice. `null` when there is none (explicit, as `usageLimit`).
   */
  limitFailover?: ChatLimitFailover | null;
  /**
   * Agent-chat tabs only: a busy account switch in flight (`agent-chat/busy-switch.ts`), persisted
   * before each step so a daemon restart finishes it. While set, the daemon refuses other turns
   * into the chat with `TURN_NOT_IDLE`. `null` when there is none: cleared with an explicit
   * `null` (a client merges summaries field-wise). Absent from an older daemon (= none).
   */
  accountSwitch?: ChatBusySwitchState | null;
  /**
   * Agent-chat tabs only: the prompts scheduled to be sent into this chat, in send order
   * (`agent-chat/scheduled-prompts.ts`). Published as `[]` once the last one went out or was
   * cancelled — never by dropping the key (a client merges summaries field-wise). Absent from an
   * older daemon, and on a chat that never had one (= none).
   */
  scheduledPrompts?: ScheduledPromptView[];
}

// --- Thread lineage (spec 2026-10-14 §6) ------------------------------------

/** `POST /api/sessions/:id/fork`. */
export interface ForkSessionResponse {
  /** The new fork tab, in the parent's project. */
  session: SessionSummary;
  lineage: ThreadLineage;
  strategy: ThreadForkStrategy;
  /**
   * A continuation in another agent or account (`ForkSessionRequest.refId` / `accountId`): what
   * its budgeted transcript carries. Absent for an ordinary fork, and when the host answered a
   * repeat of a fork it had already made.
   */
  handoff?: ForkHandoffSummary;
}

/** A thread named by a lineage, as the daemon knows it now. */
export interface LineageSessionRef {
  sessionId: string;
  /** The tab's title; the id when the tab is gone. */
  title: string;
  /** False when the tab was closed (its thread deleted). */
  exists: boolean;
}

/** One child of a thread: a tab whose lineage names it. */
export interface LineageChild extends LineageSessionRef {
  relation: ThreadLineage["relation"];
  createdAt: string;
  forkedFrom?: ThreadLineage["forkedFrom"];
  /** The child's own §6.4 status, for the children list. */
  chatSessionStatus?: AgentChatThreadSessionStatus;
  latestTurnState?: AgentChatLatestTurnSummary["state"];
}

/** `GET /api/sessions/:id/lineage`. */
export interface SessionLineageResponse {
  sessionId: string;
  lineage: ThreadLineage | null;
  parent: LineageSessionRef | null;
  /** Oldest first. */
  children: LineageChild[];
  /** Merges waiting for a busy parent: this thread's own, and those addressed to it. */
  pendingMerges: PendingMergeBack[];
}

export interface CreateSessionRequest {
  kind: RegistryKind;
  refId: string;
  projectPath?: string;
  cwd?: string;
  cols?: number;
  rows?: number;
  title?: string;
  accountId?: string;
  /**
   * Resume this past conversation (an id from GET /api/agents/conversations)
   * instead of starting a fresh one. Ignored when the agent has no known
   * resume flag; the daemon substitutes it into the entry's `resumeArgs`.
   */
  resumeConversationId?: string;
  /**
   * A first line to TYPE into the fresh PTY (the daemon appends the newline).
   * It is delivered exactly like keystrokes on `/input` — the shell, not the
   * daemon, decides what to do with it — so it is never executed out-of-band
   * and needs no quoting beyond what the user would type themselves. Capped at
   * MAX_INITIAL_COMMAND chars; longer is a 400. Exists so a client-side
   * "scaffold this project" flow doesn't have to race the shell's first prompt
   * with a sleep + a droppable WS frame.
   */
  initialCommand?: string;
  /**
   * The agent-chat launch block (agent chat design spec §6.1), required in
   * practice for `kind: "agent-chat"` and ignored for every other kind: the
   * model selection, the permission mode the session is started in, and an
   * optional conversation to resume — one the adapter cannot use is refused at
   * creation with 400 `RESUME_UNAVAILABLE` rather than opening a fresh thread
   * the user believes is their old one.
   *
   * `accountId` is carried at the top level (shared with the terminal path);
   * `chat.accountId` exists on the field type for host-side callers and clients
   * may leave it unset.
   */
  chat?: CreateAgentChatSessionFields;
  /**
   * The Agent Profile (`session-profiles.ts`) an agent-chat session launches with. Absent =
   * Global (the agent's own setup), as for every client that predates profiles. Carried at the
   * top level like `accountId`; `chat.profileId` exists on the field type for host-side callers.
   * Any other kind naming one (non-null) is refused with 400 `INVALID_PROFILE`: a terminal launch
   * always uses the agent's Global setup.
   */
  profileId?: string;
  /**
   * Who starts this session (persisted on the tab record): a workflow run (workflows spec §5.10)
   * or the Knowledge Graph plugin's indexer. Agent-chat sessions only.
   */
  owner?: SessionOwner;
  /**
   * boxes: run this terminal in that box (Ephemeral AI VMs spec §8.8, §13.3 "Watch"), whatever
   * `projectPath` is — a temporary box's terminal sits in its chat's project. `cwd` defaults to
   * the box user's home. Only plain shells; refused for a destroyed box. Without it, a terminal
   * in a box project runs in that project's box anyway.
   */
  boxId?: string;
}

/** Longest `CreateSessionRequest.initialCommand` the daemon will type. */
export const MAX_INITIAL_COMMAND = 4096;

export interface RenameSessionRequest {
  /** New label; empty/whitespace reverts to the registry entry's default name. */
  title: string;
  /**
   * This title is the client's **auto-seed** from the thread's first message
   * (agent chat spec §7.7), not a rename the user typed.
   *
   * The two must be told apart: a provider that later reports a better name
   * through `thread.metadata.updated` may replace a seed but must never
   * overwrite a manual rename (§5.1). Without this flag the seed travels the
   * same route as a rename, marks the thread manually renamed, and no
   * provider retitle can ever fire — which is every real thread, because the
   * client seeds on the first message.
   *
   * Ignored for terminal sessions, which have no such notion.
   */
  seed?: boolean;
}

export interface ReorderSessionsRequest {
  /** Project whose session tabs are being reordered. */
  projectPath: string;
  /** Session ids in the desired left-to-right order. */
  ids: string[];
}

export interface SessionInputRequest {
  data: string;
}

export interface SessionResizeRequest {
  cols: number;
  rows: number;
}

/**
 * Query parameters of `POST /api/sessions/:id/upload` — a file dropped/pasted
 * onto a terminal. The request body is the raw file bytes
 * (`Content-Type: application/octet-stream`).
 */
export interface SessionUploadRequest {
  /** Original filename (may be empty for clipboard images). */
  name: string;
  /** MIME type if known (e.g. "image/png"). */
  type?: string;
}

export interface SessionUploadResponse {
  /** Absolute daemon-side path the agent can read. */
  path: string;
  /** Final on-disk basename (sanitized). */
  name: string;
  /** Bytes written. */
  size: number;
}

// Browsers — a server-side headless Chromium tab owned by the daemon (one
// Chromium PROCESS per project, one CDP page per tab). Streamed over /ws-browser.

export type BrowserViewportMode = "desktop" | "mobile";

export type BrowserStatus = "stopped" | "starting" | "running" | "crashed" | "error";

export interface BrowserSummary {
  id: string;
  projectPath: string;
  /** Last known URL (persisted; re-navigated to on relaunch). */
  url: string;
  /** Last known page title ("" until first load). */
  title: string;
  viewportMode: BrowserViewportMode;
  /** Per-project tab sort key (ascending); assigned by the daemon. */
  order: number;
  createdAt: string;
  status: BrowserStatus;
  /** False when Chromium had to be launched with --no-sandbox (UI shows a warning). */
  sandboxed: boolean;
  /** Launch/runtime error tail when status === "error". */
  errorMessage?: string;
  /**
   * boxes: where the tab's Chromium runs. "box": inside the project's Linux VM (its
   * localhost is the VM's). Absent from older daemons, which only ran it on the host.
   */
  runsIn?: "host" | "box";
  /** boxes: while status === "starting", the launch's latest step (installing Chromium in the VM). */
  progress?: string;
}

export interface CreateBrowserRequest {
  projectPath: string;
  /** Initial URL; defaults to "about:blank". */
  url?: string;
}

export interface BrowserSuggestionsResponse {
  /** Detected dev-server origins for the project, most recent first (≤ 8). */
  urls: string[];
}

// Design Mode pick payload. Extracted in-page, then RE-CLAMPED server-side
// (see apps/daemon/src/browser-pick.ts) — page output is hostile.

export interface BrowserPickTarget {
  tagName: string;
  /** Verified-unique CSS selector (bottom-up, :nth-of-type disambiguated). */
  selector: string;
  /** Human-readable ancestor path, e.g. "div#app > main > button.save". */
  elementPath: string;
  cssClasses: string[];
  /** Allow-listed attributes only. */
  attributes: Record<string, string>;
  /** ~16-property getComputedStyle subset. */
  computedStyles: Record<string, string>;
  rectViewport: { x: number; y: number; width: number; height: number };
  accessibility: { role: string; name: string };
  /** React _debugSource, when the dev build provides it: "file:line:col". */
  reactSource?: string;
  reactComponents?: string[];
  textSnippet: string;
  /** outerHTML, scripts stripped, ≤ 4096 chars. */
  htmlSnippet: string;
}

export interface BrowserPickPayload {
  page: {
    /** Origin + path only (query/hash stripped). */
    url: string;
    title: string;
    viewport: { width: number; height: number };
    viewportMode: BrowserViewportMode;
  };
  target: BrowserPickTarget;
  /** Cropped PNG (element rect + 8px pad), base64, ≤ 2 MB; omitted on overflow. */
  screenshotBase64?: string;
}

// /ws-browser wire protocol. Server→client pixels are BINARY frames:
// [u8 type=BROWSER_FRAME_TYPE_JPEG][36-byte tab id (uuid ascii)][JPEG bytes].
// Everything else is JSON text.

export const BROWSER_FRAME_TYPE_JPEG = 1;

export interface BrowserStateMessage {
  t: "state";
  id: string;
  url: string;
  title: string;
  loading: boolean;
  canGoBack: boolean;
  canGoForward: boolean;
  viewportMode: BrowserViewportMode;
  status: BrowserStatus;
  sandboxed: boolean;
}

export type BrowserServerJsonMessage =
  | BrowserStateMessage
  | { t: "picked"; id: string; payload: BrowserPickPayload }
  /** Remote focus moved onto (true) / off (false) a text-editable element —
   *  drives the mobile client's auto keyboard raise/dismiss. */
  | { t: "focus"; id: string; editable: boolean }
  | { t: "end"; id: string }
  | { t: "pong" };

export type BrowserClientMessage =
  | { t: "sub"; id: string }
  | { t: "unsub"; id: string }
  | {
      t: "pointer";
      id: string;
      kind: "move" | "down" | "up";
      x: number;
      y: number;
      button: "none" | "left" | "middle" | "right";
      modifiers: number;
      clickCount: number;
    }
  | { t: "wheel"; id: string; x: number; y: number; dx: number; dy: number }
  | {
      t: "key";
      id: string;
      kind: "down" | "up" | "char";
      key: string;
      code: string;
      text?: string;
      modifiers: number;
      /** DOM keyCode → CDP windowsVirtualKeyCode; required for Chromium to act
       *  on non-printable keys (Backspace/Delete/arrows/Enter). */
      keyCode?: number;
    }
  | {
      t: "touch";
      id: string;
      kind: "start" | "move" | "end";
      points: Array<{ x: number; y: number }>;
    }
  | {
      /** Client clipboard text → CDP Input.insertText into the remote focus
       *  (the remote Chromium cannot see the viewer's clipboard). */
      t: "insertText";
      id: string;
      text: string;
    }
  | { t: "nav"; id: string; action: "goto" | "back" | "forward" | "reload"; url?: string }
  | { t: "viewport"; id: string; mode: BrowserViewportMode }
  | { t: "pick"; id: string; on: boolean }
  | { t: "ping" };

export interface EventMessage<TPayload = unknown> {
  id: string;
  channel: string;
  type: string;
  createdAt: string;
  payload: TPayload;
}

// System status — host observability for a headless VPS. Linux-only (everything
// is read from /proc); off Linux each response is `supported: false` with zeroed
// or empty data, the same host-gating shape FsCapabilitiesResponse uses.

export interface SystemResourcesResponse {
  /** False when the host has no /proc (non-Linux); the values below are then zeroed. */
  supported: boolean;
  /** Whole-host CPU load, averaged over the interval between the last two reads. */
  cpu: { percent: number; cores: number };
  /** `availableBytes` is MemAvailable, not MemFree: reclaimable page cache is not "used". */
  memory: { totalBytes: number; availableBytes: number; usedPercent: number };
  /**
   * Filesystem holding the file-browser sandbox root (where projects live). The
   * three numbers are `null` when the volume could not be measured (statfs
   * failed, or the host is not Linux) — "unknown", which a client must render
   * differently from a genuine 0 bytes / 0% full.
   */
  workspacesDisk: {
    totalBytes: number | null;
    freeBytes: number | null;
    usedPercent: number | null;
    path: string;
  };
  /**
   * Bytes/s over every non-virtual network interface (loopback, veth, bridges
   * excluded). Null until two samples exist. Absent from daemons that predate it.
   */
  network?: { rxBps: number; txBps: number } | null;
  /** Bytes/s read from / written to whole block devices. Null until two samples exist. */
  diskIo?: { readBps: number; writeBps: number } | null;
  /** 1, 5 and 15 minute load averages. */
  loadAverage?: [number, number, number];
  uptimeSeconds?: number;
  host?: { hostname: string; kernel: string; arch: string; user: string };
}

/** Linux scheduler state of a process, from /proc/<pid>/stat. */
export type SystemProcessState = "running" | "sleeping" | "disk-wait" | "stopped" | "zombie" | "idle" | "other";

/** Orquester infrastructure a process row is, for highlighting. */
export type SystemProcessRole = "daemon" | "agent-host" | "tmux";

/** One process on the host (GET /api/system/processes). */
export interface SystemProcessInfo {
  pid: number;
  ppid: number;
  /** Kernel comm name (truncated to 15 chars by Linux). */
  name: string;
  /** Full argv, space-joined; falls back to `name` when argv is empty. */
  cmdline: string;
  rssBytes: number;
  /** Session whose tmux pane is the nearest ancestor, when the pid belongs to one. */
  sessionId?: string;
  /**
   * Inside this daemon's own tree: started by Orquester. Daemons that predate
   * whole-host listing omit it (and list only their own tree, where every row
   * is managed).
   */
  managed?: boolean;
  /**
   * `/api/system/processes/kill` would accept it: a process of this daemon's own
   * tree or of the user the daemon runs as — the same processes that user could
   * signal from a terminal tab — minus the daemon, the tmux server, the agent
   * host and every process they run under. Daemons that predate it omit it;
   * there only a managed row without a `role` is a target.
   */
  stoppable?: boolean;
  role?: SystemProcessRole;
  /**
   * Share of the whole host's CPU (every core together = 100) since the previous
   * scan. Null on the first sight of a process or after a long gap between scans.
   */
  cpuPercent?: number | null;
  state?: SystemProcessState;
  threads?: number;
  /** Owner's user name, or the numeric uid when /etc/passwd does not name it. */
  user?: string;
  /** Epoch milliseconds. */
  startedAt?: number;
  /**
   * Block I/O bytes/s since the previous scan. Null when not measurable: the
   * kernel only exposes /proc/<pid>/io to the process owner, and the first scan
   * has nothing to subtract from.
   */
  diskReadBps?: number | null;
  diskWriteBps?: number | null;
}

/**
 * `GET /api/system/processes?scope=`: `tree` (the default) lists only this
 * daemon's own tree — what clients that predate whole-host listing expect, as
 * they offer Stop on every row; `host` lists every user-space process.
 */
export type SystemProcessesScope = "tree" | "host";

export interface SystemProcessesResponse {
  supported: boolean;
  /** The daemon's own pid — a tree root, and never a valid kill target. */
  daemonPid: number;
  /**
   * Flat list (parent before child is not guaranteed); ascending by pid.
   * Kernel threads are never listed; `managed` marks this daemon's own tree.
   */
  processes: SystemProcessInfo[];
}

/**
 * `GET /api/system/processes/:pid`: what one process' expanded row shows on top
 * of its {@link SystemProcessInfo}, read on demand rather than for every scan.
 * The kernel lets only the owner resolve exe, cwd and fd, so for another user's
 * process those are `null`; a gone pid answers `found: false`.
 */
export interface SystemProcessDetailsResponse {
  supported: boolean;
  pid: number;
  found: boolean;
  /**
   * Epoch milliseconds, so a client can tell the process it asked about from
   * one that was handed the same pid since. Null when unreadable.
   */
  startedAt: number | null;
  /** Resolved /proc/<pid>/exe; a binary replaced on disk ends in " (deleted)". */
  exe: string | null;
  /** Resolved /proc/<pid>/cwd. */
  cwd: string | null;
  /** Entries in /proc/<pid>/fd. */
  openFiles: number | null;
  /** cgroup path (the v2 unified one when present), e.g. "/system.slice/orquester.service". */
  cgroup: string | null;
}

/** What a kill sends: a SIGTERM the process may handle, or an uncatchable SIGKILL. */
export type KillProcessSignal = "SIGTERM" | "SIGKILL";

export interface KillProcessRequest {
  pid: number;
  /** Absent means SIGTERM, which is all a client that predates the choice asks for. */
  signal?: KillProcessSignal;
}

export interface KillProcessResponse {
  ok: boolean;
  /** How many pids (the target plus its descendants) were signalled. */
  killed: number;
  /**
   * The signal that was sent. Absent from a daemon that predates the choice
   * and so sent SIGTERM whatever was asked.
   */
  signal?: KillProcessSignal;
}

/**
 * Why a kill was refused. Discriminated so a client can tell "you cannot touch
 * that one" (protected/unmanaged) from "this host cannot do it at all"
 * (unsupported) without matching on the human-readable message.
 */
export type KillProcessErrorCode =
  | "INVALID_PID"
  | "INVALID_SIGNAL"
  | "PROCESS_NOT_MANAGED"
  | "PROCESS_PROTECTED"
  | "UNSUPPORTED_PLATFORM";

export interface KillProcessErrorResponse {
  code: KillProcessErrorCode;
  message: string;
}

/** A listening TCP socket owned by a process in the daemon's tree. */
export interface SystemPortInfo {
  port: number;
  /** Decoded bind address, e.g. "127.0.0.1", "0.0.0.0", "::". */
  address: string;
  pid: number;
  processName: string;
  sessionId?: string;
}

export interface SystemPortsResponse {
  supported: boolean;
  /** Ascending by port, then pid, then address. */
  ports: SystemPortInfo[];
}

export interface OrquesterApi {
  /** boxes: with `projectPath`, the prerequisites where that project's desktops run (its VM for a box project). */
  desktopHostStatus(projectPath?: string): Promise<DesktopHostStatus>;
  listDesktops(projectPath: string): Promise<DesktopSummary[]>;
  desktopSuggestions(projectPath: string): Promise<DesktopSuggestionsResponse>;
  createDesktop(request: CreateDesktopRequest): Promise<DesktopSummary>;
  stopDesktop(id: string): Promise<DesktopSummary>;
  restartDesktop(id: string): Promise<DesktopSummary>;
  /** Switch the video backend (restarts only the stream). */
  updateDesktop(id: string, request: UpdateDesktopRequest): Promise<DesktopSummary>;
  closeDesktop(id: string): Promise<void>;
  launchDesktopApp(id: string, request: LaunchAppRequest): Promise<DesktopAppSummary>;
  stopDesktopApp(id: string, appId: string, force?: boolean): Promise<void>;
  desktopWindowAction(id: string, windowId: string, action: DesktopWindowAction): Promise<void>;
  health(): Promise<HealthResponse>;
  info(): Promise<ServerInfoResponse>;
  daemonConfig(): Promise<DaemonConfig>;
  clientConfig(): Promise<ClientConfig>;
  listWorkspaces(): Promise<WorkspaceSummary[]>;
  listProjects(workspace: string): Promise<ProjectSummary[]>;
  usage(force?: boolean): Promise<UsageResponse>;
  usageHistory(range: string, timeZone: string, force?: boolean): Promise<UsageHistoryResponse>;
  /** Machines (`machineRoutes`): tailnet peers and paired machines with the owner's policy. */
  listMachines(): Promise<MachinesResponse>;
  getMachine(id: string): Promise<MachineResponse>;
  /** Owner only. */
  updateMachine(id: string, request: UpdateMachineRequest): Promise<MachineResponse>;
  /** Owner only: unpairs a paired machine; resets an unpaired peer's policy. */
  removeMachine(id: string): Promise<RemoveMachineResponse>;
  /** Owner only; call again with `acceptHostKeyFingerprint` after a `confirm-host-key` answer. */
  pairMachineOverSsh(id: string, request: PairMachineOverSshRequest): Promise<PairMachineOverSshResponse>;
  wakeMachine(id: string): Promise<WakeMachineResponse>;
  restartMachine(id: string): Promise<RestartMachineResponse>;
}

export interface HttpApiClientOptions {
  baseUrl: string;
  /** The bearer: a session or API token (`authRoutes`), never the password. */
  password?: string;
  fetch?: typeof fetch;
}

export class HttpOrquesterApiClient implements OrquesterApi {
  private readonly baseUrl: string;
  private readonly password?: string;
  private readonly fetchImpl: typeof fetch;

  constructor(options: HttpApiClientOptions) {
    this.baseUrl = options.baseUrl.replace(/\/$/, "");
    this.password = options.password;
    this.fetchImpl = options.fetch ?? fetch;
  }

  health(): Promise<HealthResponse> {
    return this.get("/health");
  }

  desktopHostStatus(projectPath?: string): Promise<DesktopHostStatus> {
    return this.get(projectPath ? `${desktopRoutes.host}?projectPath=${encodeURIComponent(projectPath)}` : desktopRoutes.host);
  }

  listDesktops(projectPath: string): Promise<DesktopSummary[]> {
    return this.get(`${desktopRoutes.list}?projectPath=${encodeURIComponent(projectPath)}`);
  }

  desktopSuggestions(projectPath: string): Promise<DesktopSuggestionsResponse> {
    return this.get(`${desktopRoutes.suggestions}?projectPath=${encodeURIComponent(projectPath)}`);
  }

  createDesktop(request: CreateDesktopRequest): Promise<DesktopSummary> {
    return this.post(desktopRoutes.create, request);
  }

  stopDesktop(id: string): Promise<DesktopSummary> {
    return this.post(desktopRoutes.stop(id));
  }

  restartDesktop(id: string): Promise<DesktopSummary> {
    return this.post(desktopRoutes.restart(id));
  }

  updateDesktop(id: string, request: UpdateDesktopRequest): Promise<DesktopSummary> {
    return this.send("PATCH", desktopRoutes.desktop(id), request);
  }

  closeDesktop(id: string): Promise<void> {
    return this.delete(desktopRoutes.desktop(id));
  }

  launchDesktopApp(id: string, request: LaunchAppRequest): Promise<DesktopAppSummary> {
    return this.post(desktopRoutes.apps(id), request);
  }

  stopDesktopApp(id: string, appId: string, force = false): Promise<void> {
    return this.delete(`${desktopRoutes.app(id, appId)}${force ? "?force=1" : ""}`);
  }

  desktopWindowAction(id: string, windowId: string, action: DesktopWindowAction): Promise<void> {
    return this.post(desktopRoutes.windowAction(id, windowId, action));
  }

  info(): Promise<ServerInfoResponse> {
    return this.get("/api/info");
  }

  listMachines(): Promise<MachinesResponse> {
    return this.get(machineRoutes.list);
  }

  getMachine(id: string): Promise<MachineResponse> {
    return this.get(machineRoutes.machine(id));
  }

  updateMachine(id: string, request: UpdateMachineRequest): Promise<MachineResponse> {
    return this.send("PATCH", machineRoutes.machine(id), request);
  }

  removeMachine(id: string): Promise<RemoveMachineResponse> {
    return this.delete(machineRoutes.machine(id));
  }

  pairMachineOverSsh(id: string, request: PairMachineOverSshRequest): Promise<PairMachineOverSshResponse> {
    return this.post(machineRoutes.pairSsh(id), request);
  }

  wakeMachine(id: string): Promise<WakeMachineResponse> {
    return this.post(machineRoutes.wake(id));
  }

  restartMachine(id: string): Promise<RestartMachineResponse> {
    return this.post(machineRoutes.restart(id));
  }

  daemonConfig(): Promise<DaemonConfig> {
    return this.get("/api/config/daemon");
  }

  clientConfig(): Promise<ClientConfig> {
    return this.get("/api/config/client");
  }

  listWorkspaces(): Promise<WorkspaceSummary[]> {
    return this.get("/api/workspaces");
  }

  listProjects(workspace: string): Promise<ProjectSummary[]> {
    return this.get(`/api/workspaces/${encodeURIComponent(workspace)}/projects`);
  }

  createProject(workspace: string, req: CreateProjectRequest): Promise<ProjectSummary> {
    return this.post(`/api/workspaces/${encodeURIComponent(workspace)}/projects`, req);
  }

  listProjectTemplates(): Promise<ProjectTemplatesResponse> {
    return this.get("/api/templates");
  }

  listRepos(accountId: string): Promise<RepoSummary[]> {
    return this.get(`/api/accounts/${encodeURIComponent(accountId)}/repos`);
  }

  listOwners(accountId: string): Promise<OwnerSummary[]> {
    return this.get(`/api/accounts/${encodeURIComponent(accountId)}/orgs`);
  }

  setAccountToken(accountId: string, token: string, tokenExpiresAt?: string): Promise<void> {
    return this.post(`/api/accounts/${encodeURIComponent(accountId)}/token`, {
      token,
      ...(tokenExpiresAt ? { tokenExpiresAt } : {})
    });
  }

  uploadSessionFile(id: string, meta: SessionUploadRequest, data: UploadData): Promise<SessionUploadResponse> {
    return this.postBytes(`/api/sessions/${encodeURIComponent(id)}/upload`, { name: meta.name, type: meta.type }, data);
  }

  uploadFsEntry(meta: FsUploadRequest, data: UploadData): Promise<FsUploadResponse> {
    return this.postBytes(
      "/api/fs/upload",
      { destDir: meta.destDir, relativePath: meta.relativePath, onConflict: meta.onConflict },
      data
    );
  }

  getFsCapabilities(): Promise<FsCapabilitiesResponse> {
    return this.get("/api/fs/capabilities");
  }

  // Host storage (Settings → Host status → Storage); see ./storage.ts.

  storageStatus(): Promise<StorageStatusResponse> {
    return this.get(storageRoutes.status);
  }

  startStorageScan(request: StorageScanRequest): Promise<StorageStatusResponse> {
    return this.post(storageRoutes.scan, request);
  }

  cancelStorageScan(): Promise<StorageStatusResponse> {
    return this.delete(storageRoutes.scan);
  }

  storageTree(volume: string, path?: string, depth?: number): Promise<StorageTreeResponse> {
    const query = new URLSearchParams({ volume });
    if (path !== undefined) query.set("path", path);
    if (depth !== undefined) query.set("depth", String(depth));
    return this.get(`${storageRoutes.tree}?${query.toString()}`);
  }

  deleteStorageEntry(request: StorageDeleteRequest): Promise<StorageDeleteResponse> {
    return this.post(storageRoutes.delete, request);
  }

  renameStorageEntry(request: StorageRenameRequest): Promise<StorageRenameResponse> {
    return this.post(storageRoutes.rename, request);
  }

  usage(force?: boolean): Promise<UsageResponse> {
    return this.get(`/api/usage${force ? "?refresh=1" : ""}`);
  }

  /** `range` is "24h" or "<N>d" (1–90); days are cut in `timeZone`. `force` waits for a fresh scan. */
  usageHistory(range: string, timeZone: string, force?: boolean): Promise<UsageHistoryResponse> {
    const query = new URLSearchParams({ range, tz: timeZone });
    if (force) query.set("refresh", "1");
    return this.get(`/api/usage/history?${query.toString()}`);
  }

  // Device-code account links (Settings → Accounts) for Grok and Codex. Start
  // returns the prompt to show the user; the daemon polls the provider itself
  // and broadcasts `<agent>-link.changed` on the agent-accounts channel as the
  // state moves.

  getDeviceLink(agent: DeviceLinkAgent): Promise<DeviceLinkStatus> {
    return this.get(`/api/agent-accounts/${agent}/link`);
  }

  startDeviceLink(agent: DeviceLinkAgent): Promise<DeviceLink> {
    return this.post(`/api/agent-accounts/${agent}/link`);
  }

  cancelDeviceLink(agent: DeviceLinkAgent): Promise<DeviceLinkStatus> {
    return this.delete(`/api/agent-accounts/${agent}/link`);
  }

  // The Claude account's sign-in link: start returns the authorize URL, the
  // pasted code completes it as a managed account; `claude-link.changed`
  // carries the state.

  getClaudeOAuthLink(): Promise<ClaudeOAuthLinkStatus> {
    return this.get("/api/agent-accounts/claude/link");
  }

  startClaudeOAuthLink(): Promise<ClaudeOAuthLink> {
    return this.post("/api/agent-accounts/claude/link");
  }

  submitClaudeOAuthCode(req: SubmitClaudeOAuthCodeRequest): Promise<AgentAccount> {
    return this.post("/api/agent-accounts/claude/link/code", req);
  }

  cancelClaudeOAuthLink(): Promise<ClaudeOAuthLinkStatus> {
    return this.delete("/api/agent-accounts/claude/link");
  }

  deleteFsEntry(path: string): Promise<{ ok: true }> {
    return this.delete(`/api/fs?path=${encodeURIComponent(path)}`);
  }

  renameFsEntry(path: string, newName: string): Promise<{ ok: true }> {
    return this.post("/api/fs/rename", { path, newName });
  }

  // Agent Profiles (`session-profiles.ts`). Every mutation carries the profile's revision; a
  // stale one is a 409 `PROFILE_CONFLICT`, thrown like any other failed request.

  listSessionProfiles(): Promise<SessionProfileListResponse> {
    return this.get(sessionProfileRoutes.list);
  }

  getSessionProfile(profileId: string): Promise<SessionProfileDetail> {
    return this.get(sessionProfileRoutes.profile(profileId));
  }

  createSessionProfile(request: CreateSessionProfileRequest): Promise<SessionProfileDetail> {
    return this.post(sessionProfileRoutes.list, request);
  }

  updateSessionProfile(profileId: string, request: UpdateSessionProfileRequest): Promise<SessionProfileDetail> {
    return this.put(sessionProfileRoutes.profile(profileId), request);
  }

  /**
   * `expectWorkflowUses`: the delete guard's precondition — the ids of the workflows the caller
   * showed as using the profile (`[]`: none); a mismatch is a 409 `WORKFLOW_USES_CHANGED`.
   */
  deleteSessionProfile(profileId: string, revision: string, options: { expectWorkflowUses?: readonly string[] } = {}): Promise<DeleteSessionProfileResponse> {
    const expect = options.expectWorkflowUses === undefined ? "" : `&expectWorkflowUses=${encodeURIComponent(options.expectWorkflowUses.join(","))}`;
    return this.delete(`${sessionProfileRoutes.profile(profileId)}?revision=${encodeURIComponent(revision)}${expect}`);
  }

  /** The workflows whose agent blocks launch with the profile (the delete guard's list). */
  getProfileWorkflowReferences(profileId: string): Promise<ProfileReferencesResponse> {
    return this.get(workflowRoutes.profileReferences(profileId));
  }

  duplicateSessionProfile(profileId: string, request: DuplicateSessionProfileRequest = {}): Promise<SessionProfileDetail> {
    return this.post(sessionProfileRoutes.duplicate(profileId), request);
  }

  getSessionProfileItem(profileId: string, itemId: string): Promise<SessionProfileItemDetail> {
    return this.get(sessionProfileRoutes.item(profileId, itemId));
  }

  createSessionProfileItem(profileId: string, request: CreateSessionProfileItemRequest): Promise<SessionProfileMutationResponse> {
    return this.post(sessionProfileRoutes.items(profileId), request);
  }

  updateSessionProfileItem(
    profileId: string,
    itemId: string,
    request: UpdateSessionProfileItemRequest
  ): Promise<SessionProfileMutationResponse> {
    return this.put(sessionProfileRoutes.item(profileId, itemId), request);
  }

  deleteSessionProfileItem(profileId: string, itemId: string, revision: string): Promise<SessionProfileMutationResponse> {
    return this.delete(`${sessionProfileRoutes.item(profileId, itemId)}?revision=${encodeURIComponent(revision)}`);
  }

  setSessionProfileItemEnabled(
    profileId: string,
    itemId: string,
    revision: string,
    enabled: boolean
  ): Promise<SessionProfileMutationResponse> {
    return this.post(sessionProfileRoutes.itemEnabled(profileId, itemId), { revision, enabled });
  }

  readSessionProfileInstructions(profileId: string): Promise<SessionProfileInstructionsResponse> {
    return this.get(sessionProfileRoutes.instructions(profileId));
  }

  writeSessionProfileInstructions(profileId: string, revision: string, text: string): Promise<SessionProfileDetail> {
    return this.put(sessionProfileRoutes.instructions(profileId), { revision, text });
  }

  getSessionProfilePrepareStatus(profileId: string): Promise<SessionProfilePrepareStatusResponse> {
    return this.get(sessionProfileRoutes.prepareStatus(profileId));
  }

  getSessionProfileGlobalSource(profileId: string, agent: AgentProfileAgentId): Promise<SessionProfileGlobalSourceResponse> {
    return this.get(`${sessionProfileRoutes.importGlobal(profileId)}?agent=${encodeURIComponent(agent)}`);
  }

  importSessionProfileFromGlobal(profileId: string, request: ImportSessionProfileFromGlobalRequest): Promise<SessionProfileImportResponse> {
    return this.post(sessionProfileRoutes.importGlobal(profileId), request);
  }

  scanSessionProfileGitImport(profileId: string, request: SessionProfileImportGitRequest): Promise<ProfileImportScanResponse> {
    return this.post(sessionProfileRoutes.importGit(profileId), request);
  }

  /** Streams a `.zip` or `.md` file as the raw body (never base64); the daemon extracts and scans it. */
  scanSessionProfileUpload(profileId: string, name: string, data: UploadData): Promise<ProfileImportScanResponse> {
    return this.postBytes(sessionProfileRoutes.importUpload(profileId), { name }, data);
  }

  takeSessionProfileImport(profileId: string, importId: string, request: TakeSessionProfileImportRequest): Promise<SessionProfileImportResponse> {
    return this.post(sessionProfileRoutes.importScan(profileId, importId), request);
  }

  copySessionProfileItems(profileId: string, request: CopySessionProfileItemsRequest): Promise<SessionProfileImportResponse> {
    return this.post(sessionProfileRoutes.copyFrom(profileId), request);
  }

  addSessionProfilePlugin(profileId: string, request: AddSessionProfilePluginRequest): Promise<SessionProfileImportResponse> {
    return this.post(sessionProfileRoutes.plugins(profileId), request);
  }

  /** The profile as a portable `.zip` (no secret values). */
  async exportSessionProfile(profileId: string): Promise<ArrayBuffer> {
    const response = await this.fetchImpl(`${this.baseUrl}${sessionProfileRoutes.exportProfile(profileId)}`, {
      headers: this.authHeaders()
    });
    if (!response.ok) {
      throw new Error(`Orquester API request failed: ${response.status} ${response.statusText}`);
    }
    return response.arrayBuffer();
  }

  /** A new profile from an export `.zip`, streamed as the raw body. */
  importSessionProfile(name: string, data: UploadData): Promise<ImportSessionProfileResponse> {
    return this.postBytes(sessionProfileRoutes.importProfile, { name }, data);
  }

  eventsUrl(): string {
    const url = new URL(this.baseUrl);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    url.pathname = "/events";
    return url.toString();
  }

  private async get<T>(path: string): Promise<T> {
    const response = await this.fetchImpl(`${this.baseUrl}${path}`, {
      headers: this.authHeaders()
    });

    if (!response.ok) {
      throw new Error(`Orquester API request failed: ${response.status} ${response.statusText}`);
    }

    return response.json() as Promise<T>;
  }

  private async delete<T>(path: string): Promise<T> {
    const response = await this.fetchImpl(`${this.baseUrl}${path}`, {
      method: "DELETE",
      headers: this.authHeaders()
    });

    if (!response.ok) {
      throw new Error(`Orquester API request failed: ${response.status} ${response.statusText}`);
    }

    if (response.status === 204) {
      return undefined as T;
    }

    return response.json() as Promise<T>;
  }

  private post<T>(path: string, body?: unknown): Promise<T> {
    return this.send("POST", path, body);
  }

  private put<T>(path: string, body: unknown): Promise<T> {
    return this.send("PUT", path, body);
  }

  private async send<T>(method: "POST" | "PUT" | "PATCH", path: string, body?: unknown): Promise<T> {
    const response = await this.fetchImpl(`${this.baseUrl}${path}`, {
      method,
      headers: {
        ...this.authHeaders(),
        ...(body === undefined ? {} : { "Content-Type": "application/json" })
      },
      body: body === undefined ? undefined : JSON.stringify(body)
    });

    if (!response.ok) {
      throw new Error(`Orquester API request failed: ${response.status} ${response.statusText}`);
    }

    // 204 No Content (e.g. POST /api/accounts/:id/token) has an empty body —
    // response.json() would throw. Void-returning callers get undefined.
    if (response.status === 204) {
      return undefined as T;
    }

    return response.json() as Promise<T>;
  }

  /**
   * Raw-body POST for the upload routes: `data` goes on the wire as-is (a Blob
   * streams from disk in a browser; nothing is base64'd) with the metadata as
   * query parameters.
   */
  private async postBytes<T>(path: string, query: Record<string, string | undefined>, data: UploadData): Promise<T> {
    const params = new URLSearchParams();
    for (const [key, value] of Object.entries(query)) {
      if (value !== undefined) {
        params.set(key, value);
      }
    }
    const qs = params.toString();
    const response = await this.fetchImpl(`${this.baseUrl}${path}${qs ? `?${qs}` : ""}`, {
      method: "POST",
      headers: { ...this.authHeaders(), "Content-Type": "application/octet-stream" },
      body: data
    });

    if (!response.ok) {
      throw new Error(`Orquester API request failed: ${response.status} ${response.statusText}`);
    }

    return response.json() as Promise<T>;
  }

  private authHeaders(): Record<string, string> {
    if (!this.password) {
      return {};
    }

    return {
      Authorization: `Bearer ${this.password}`
    };
  }
}
