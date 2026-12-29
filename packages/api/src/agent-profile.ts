/**
 * Agent profile (Settings > Agent config): the manager for each agent CLI's
 * own global configuration: MCP servers, skills, plugins, plugin marketplaces,
 * hooks, slash commands and the global instruction file.
 *
 * The CLIs' own files are the only source of truth: the daemon reads them for
 * every snapshot and writes them through each vendor's own path. Nothing here
 * is persisted by Orquester except the stash of items that have no native
 * "off".
 *
 * Secret values (an MCP server's env and headers) never cross the wire: a
 * view carries `{key, set: true}` and a draft sends a new value, `keep`, or
 * nothing.
 */

import type { DaemonPointingReason } from "./index.ts";

// ---------------------------------------------------------------------------
// Agents and kinds
// ---------------------------------------------------------------------------

export const AGENT_PROFILE_AGENTS = ["claude", "codex", "grok", "opencode"] as const;
export type AgentProfileAgentId = (typeof AGENT_PROFILE_AGENTS)[number];

export function isAgentProfileAgentId(value: unknown): value is AgentProfileAgentId {
  return typeof value === "string" && (AGENT_PROFILE_AGENTS as readonly string[]).includes(value);
}

export const AGENT_PROFILE_AGENT_LABELS: Record<AgentProfileAgentId, string> = {
  claude: "Claude",
  codex: "Codex",
  grok: "Grok",
  opencode: "OpenCode"
};

/** Every item kind but the instruction file, which is one document per agent, not a list. */
export const PROFILE_ITEM_KINDS = ["mcp", "skill", "plugin", "marketplace", "hook", "command"] as const;
export type ProfileItemKind = (typeof PROFILE_ITEM_KINDS)[number];

export function isProfileItemKind(value: unknown): value is ProfileItemKind {
  return typeof value === "string" && (PROFILE_ITEM_KINDS as readonly string[]).includes(value);
}

export const PROFILE_ITEM_KIND_LABELS: Record<ProfileItemKind, { one: string; many: string }> = {
  mcp: { one: "MCP server", many: "MCP servers" },
  skill: { one: "Skill", many: "Skills" },
  plugin: { one: "Plugin", many: "Plugins" },
  marketplace: { one: "Marketplace", many: "Marketplaces" },
  hook: { one: "Hook", many: "Hooks" },
  command: { one: "Command", many: "Commands" }
};

/** The kinds each agent has, in the order the panel lists them. */
export const AGENT_PROFILE_KINDS: Record<AgentProfileAgentId, readonly ProfileItemKind[]> = {
  claude: ["mcp", "skill", "plugin", "marketplace", "hook", "command"],
  codex: ["mcp", "skill", "plugin", "marketplace", "hook", "command"],
  grok: ["mcp", "skill", "plugin", "marketplace", "hook", "command"],
  opencode: ["mcp", "skill", "plugin", "command"]
};

/**
 * The kinds the owner can create from the panel's "+ Add" menu. Codex commands
 * are the deprecated `~/.codex/prompts/` (listed read-only, deletable), so
 * Codex cannot create one.
 */
export const AGENT_PROFILE_CREATABLE_KINDS: Record<AgentProfileAgentId, readonly ProfileItemKind[]> = {
  claude: ["mcp", "skill", "plugin", "marketplace", "hook", "command"],
  codex: ["mcp", "skill", "plugin", "marketplace", "hook"],
  grok: ["mcp", "skill", "plugin", "marketplace", "hook", "command"],
  opencode: ["mcp", "skill", "plugin", "command"]
};

/** The kinds "Copy to…" moves between agents. */
export const PROFILE_COPYABLE_KINDS: readonly ProfileItemKind[] = ["mcp", "skill", "command"];

// ---------------------------------------------------------------------------
// Items and snapshots
// ---------------------------------------------------------------------------

/**
 * Where an item comes from.
 * - `user` — the agent's own user-level item: editable, deletable.
 * - `plugin` — shipped by an installed plugin (`pluginId`); managed through the plugin.
 * - `inherited` — loaded from another agent's or a shared location (`ownerAgent`,
 *   or `~/.agents/skills` with no owner); edit/delete belong to the owner.
 * - `bundled` — shipped with the CLI (Codex's `.system` skills).
 * - `orquester` — written by Orquester itself (the status hooks/plugin); locked.
 * - `cli` — written and owned by the CLI (`synced/` dirs); locked.
 */
export type ProfileItemSourceType = "user" | "plugin" | "inherited" | "bundled" | "orquester" | "cli";

export interface ProfileItemSource {
  type: ProfileItemSourceType;
  /** The badge text: "User", "Plugin · superpowers", "From Claude", "Shared · ~/.agents", "Orquester". */
  label: string;
  /** For `inherited`: the agent that owns the item ("Manage in Claude"). */
  ownerAgent?: AgentProfileAgentId;
  /** For `plugin`: the owning plugin's id as the agent names it. */
  pluginId?: string;
}

/** A problem shown as an amber chip; `action` names the fix the panel offers. */
export interface ProfileItemWarning {
  code: string;
  message: string;
  action?: "trust" | "open-file";
}

export interface ProfileItem {
  /** Stable, content-derived: `<kind>:<name>`; hooks `hook:<event>:<16 hex>`. */
  id: string;
  kind: ProfileItemKind;
  name: string;
  description?: string;
  enabled: boolean;
  /** False for locked items and for inherited items the listing agent cannot disable natively. */
  toggleable: boolean;
  /** False for locked, inherited, plugin-provided, bundled and legacy items. */
  editable: boolean;
  deletable: boolean;
  locked: boolean;
  source: ProfileItemSource;
  /** Display only: the file or directory the item lives in (a stash path while off by stash). */
  path?: string;
  /** Off by stash rather than by a native flag. */
  stashed?: boolean;
  /** Content hash of the item and its on/off state; every mutation of the item carries it back. */
  revision: string;
  warnings: ProfileItemWarning[];
  /** Kind-specific one-liners for the row: an MCP transport, a hook event, a plugin version. */
  meta?: Record<string, string>;
}

export interface ProfileInstructionsInfo {
  /** The global instruction file this agent loads, whether or not it exists yet. */
  path: string;
  exists: boolean;
  bytes: number;
  lines: number;
  /** ISO time of the last modification; absent when the file does not exist. */
  mtime?: string;
  /** Content hash; `PUT …/instructions` carries it back. `""` when the file does not exist. */
  revision: string;
  /** e.g. a non-empty `AGENTS.override.md` shadows the file (Codex), a dead `GROK.md` exists (Grok). */
  warnings: ProfileItemWarning[];
  /** Grok: the dead `~/.grok/GROK.md` the panel offers to migrate into `AGENTS.md`. */
  legacyPath?: string;
}

export interface ProfileFileError {
  path: string;
  message: string;
}

export interface AgentProfileSnapshot {
  agent: AgentProfileAgentId;
  installed: boolean;
  version?: string;
  /** Hash over the whole snapshot; moves whenever anything in it moves (event dedupe only). */
  revision: string;
  instructions: ProfileInstructionsInfo;
  items: ProfileItem[];
  /** Files the adapter could not parse: the snapshot is partial and writes to them are refused. */
  fileErrors: ProfileFileError[];
  /** ISO time the snapshot was read. */
  readAt: string;
}

export interface AgentProfileAgentSummary {
  agent: AgentProfileAgentId;
  installed: boolean;
  version?: string;
  counts: Partial<Record<ProfileItemKind, number>>;
}

/** `GET /api/agent-profile` */
export interface AgentProfileOverviewResponse {
  agents: AgentProfileAgentSummary[];
}

// ---------------------------------------------------------------------------
// Editable details and drafts
// ---------------------------------------------------------------------------

/** An env or header entry as the daemon shows it: the key, never the value. */
export interface SecretEntryView {
  key: string;
  set: true;
  /** The key is configured but its value is not stored (a profile made from an export): `keep` is refused, enter one. */
  missing?: true;
}

/** An env or header entry as the client sends it: a new value, or keep the current one. Absent = removed. */
export type SecretEntryDraft = { key: string; value: string } | { key: string; keep: true };

export type McpTransport = "stdio" | "http" | "sse";

export interface McpServerView {
  name: string;
  transport: McpTransport;
  command?: string;
  args?: string[];
  cwd?: string;
  env?: SecretEntryView[];
  url?: string;
  headers?: SecretEntryView[];
  /** Per-agent, non-secret extras ({@link MCP_ADVANCED_FIELDS}). */
  advanced?: Record<string, unknown>;
  /**
   * boxes: in a chat whose project runs in a box, run this server INSIDE
   * the box rather than on the host behind `orq-agent mcp-bridge` — for a server that must act on
   * the box. Its env and header secrets then reach the box, in process env only. Absent = false.
   */
  runInBox?: boolean;
}

export interface McpServerDraft {
  name: string;
  transport: McpTransport;
  command?: string;
  args?: string[];
  cwd?: string;
  env?: SecretEntryDraft[];
  url?: string;
  headers?: SecretEntryDraft[];
  /** On update, `null` removes a key; Grok keeps the ones left out as they are on disk. */
  advanced?: Record<string, unknown>;
  /** boxes: see {@link McpServerView.runInBox}. Absent: unchanged on update, false on create. */
  runInBox?: boolean;
}

/**
 * A markdown item (skill, command): its YAML frontmatter and body. On update,
 * frontmatter keys the draft does not mention are kept as they are on disk; a
 * key set to `null` is removed.
 */
export interface MarkdownDocumentView {
  frontmatter: Record<string, unknown>;
  body: string;
}

export interface MarkdownDocumentDraft {
  /** A skill's directory name / a command's path under `commands/` without `.md` (may contain one `/` level). */
  name: string;
  frontmatter: Record<string, unknown>;
  body: string;
}

export interface HookView {
  event: string;
  matcher?: string;
  command: string;
  timeoutSec?: number;
}

export type HookDraft = HookView;

export interface PluginView {
  id: string;
  name: string;
  marketplace?: string;
  version?: string;
  description?: string;
  /** What the plugin ships, when the agent reports it. */
  provides?: Partial<Record<"skills" | "commands" | "hooks" | "mcpServers" | "agents", number>>;
}

/** Claude, Codex, Grok: a plugin from a marketplace. OpenCode: an npm spec or a local file path. */
export type PluginInstallDraft = { plugin: string; marketplace: string } | { spec: string };

export type MarketplaceSource =
  | { type: "github"; repo: string; ref?: string }
  | { type: "git"; url: string; ref?: string }
  | { type: "path"; path: string };

export interface MarketplaceView {
  name: string;
  source: MarketplaceSource;
  pluginCount?: number;
}

export interface MarketplaceDraft {
  /** Optional: the agent derives one from the source when absent. */
  name?: string;
  source: MarketplaceSource;
}

export type ProfileItemDetail =
  | { kind: "mcp"; item: ProfileItem; mcp: McpServerView }
  | {
      kind: "skill" | "command";
      item: ProfileItem;
      document: MarkdownDocumentView;
      /** A skill's other files, relative to its directory (read-only in v1). */
      files?: string[];
    }
  | { kind: "hook"; item: ProfileItem; hook: HookView }
  | { kind: "plugin"; item: ProfileItem; plugin: PluginView }
  | { kind: "marketplace"; item: ProfileItem; marketplace: MarketplaceView };

export type ProfileItemDraft =
  | { kind: "mcp"; mcp: McpServerDraft }
  | { kind: "skill"; document: MarkdownDocumentDraft }
  | { kind: "command"; document: MarkdownDocumentDraft }
  | { kind: "hook"; hook: HookDraft }
  | { kind: "plugin"; plugin: PluginInstallDraft }
  | { kind: "marketplace"; marketplace: MarketplaceDraft };

/** What a create/import/copy does when an item of that kind and name already exists. */
export type ProfileConflictPolicy = "fail" | "replace" | "keep-both";

// ---------------------------------------------------------------------------
// Requests and responses
// ---------------------------------------------------------------------------

/** `POST /api/agent-profile/:agent/items` */
export type CreateProfileItemRequest =
  | { draft: ProfileItemDraft; onConflict?: ProfileConflictPolicy }
  | {
      /** From a scan (`imports/git` or `imports/upload`): the refs to import. */
      import: { importId: string; picks: string[] };
      onConflict?: ProfileConflictPolicy;
    };

/** `PUT /api/agent-profile/:agent/items/:id` — plugins and marketplaces are not editable. */
export interface UpdateProfileItemRequest {
  revision: string;
  draft: ProfileItemDraft;
}

/** `POST /api/agent-profile/:agent/items/:id/enabled` */
export interface SetProfileItemEnabledRequest {
  revision: string;
  enabled: boolean;
}

/** `POST /api/agent-profile/:agent/items/:id/trust` — Codex hooks only. */
export interface TrustProfileItemRequest {
  revision: string;
}

/** `POST /api/agent-profile/:agent/items/:id/copy` */
export interface CopyProfileItemRequest {
  toAgent: AgentProfileAgentId;
  onConflict?: ProfileConflictPolicy;
}

/**
 * Every mutation answers the agent's fresh snapshot (for a copy: the TARGET
 * agent's), the ids it created or changed, and notes worth telling the owner
 * ("Dropped frontmatter keys the target does not know: …", "OpenCode servers
 * restart when idle").
 */
export interface ProfileMutationResponse {
  snapshot: AgentProfileSnapshot;
  itemIds: string[];
  notes: string[];
}

/** `GET /api/agent-profile/:agent/instructions` */
export interface ProfileInstructionsResponse {
  text: string;
  info: ProfileInstructionsInfo;
}

/** `PUT /api/agent-profile/:agent/instructions` — `revision` is the info's; `""` creates the file. */
export interface WriteProfileInstructionsRequest {
  text: string;
  revision: string;
}

/** `POST /api/agent-profile/:agent/instructions/migrate-legacy` (Grok's dead `GROK.md`). */
export interface MigrateLegacyInstructionsRequest {
  revision: string;
}

/** One importable thing a scan found. */
export interface ProfileImportCandidate {
  /** Opaque ref for `picks`: the path inside the scanned tree. */
  ref: string;
  kind: "skill" | "command";
  name: string;
  description?: string;
  /** Set when an item of that kind and name already exists on the agent. */
  exists: boolean;
}

/** `POST …/imports/git {url}` and `POST …/imports/upload?name=` (octet-stream body). */
export interface ProfileImportScanResponse {
  importId: string;
  candidates: ProfileImportCandidate[];
  /** e.g. "Skipped symlink skills/x", "3 files over the size cap were skipped". */
  notes: string[];
}

export interface ProfileImportGitRequest {
  url: string;
}

/** `GET /api/agent-profile/:agent/marketplaces/:name/plugins` */
export interface MarketplacePluginEntry {
  name: string;
  description?: string;
  version?: string;
  installed: boolean;
}

export interface MarketplacePluginsResponse {
  plugins: MarketplacePluginEntry[];
}

// ---------------------------------------------------------------------------
// Routes, events, errors
// ---------------------------------------------------------------------------

const agentPath = (agent: AgentProfileAgentId): string => `/api/agent-profile/${encodeURIComponent(agent)}`;

export const agentProfileRoutes = {
  overview: "/api/agent-profile",
  snapshot: agentPath,
  items: (agent: AgentProfileAgentId): string => `${agentPath(agent)}/items`,
  item: (agent: AgentProfileAgentId, id: string): string => `${agentPath(agent)}/items/${encodeURIComponent(id)}`,
  itemEnabled: (agent: AgentProfileAgentId, id: string): string =>
    `${agentPath(agent)}/items/${encodeURIComponent(id)}/enabled`,
  itemTrust: (agent: AgentProfileAgentId, id: string): string =>
    `${agentPath(agent)}/items/${encodeURIComponent(id)}/trust`,
  itemCopy: (agent: AgentProfileAgentId, id: string): string =>
    `${agentPath(agent)}/items/${encodeURIComponent(id)}/copy`,
  instructions: (agent: AgentProfileAgentId): string => `${agentPath(agent)}/instructions`,
  instructionsMigrateLegacy: (agent: AgentProfileAgentId): string =>
    `${agentPath(agent)}/instructions/migrate-legacy`,
  importGit: (agent: AgentProfileAgentId): string => `${agentPath(agent)}/imports/git`,
  importUpload: (agent: AgentProfileAgentId): string => `${agentPath(agent)}/imports/upload`,
  marketplacePlugins: (agent: AgentProfileAgentId, marketplace: string): string =>
    `${agentPath(agent)}/marketplaces/${encodeURIComponent(marketplace)}/plugins`
} as const;

/** The `/events` channel every profile change is broadcast on. */
export const AGENT_PROFILE_CHANNEL = "agent-profile";

/** `agentProfile.changed`: refetch the agent when `revision` differs from the one held. */
export interface AgentProfileChangedPayload {
  agent: AgentProfileAgentId;
  revision: string;
}

export type AgentProfileErrorCode =
  | "INVALID_REQUEST"
  /**
   * `GET …/daemon-mcp-servers?projectPath=[&cwd=]`: the `projectPath`'s real path is not inside the
   * workspaces root, or the `cwd`'s not inside that project — refused, never read. (The
   * all-projects scan, without `projectPath`, lists a project that is itself a symlink by its link
   * path: a detection-only exception, documented in the daemon's session-tools README.)
   */
  | "PATH_NOT_CONTAINED"
  | "UNKNOWN_AGENT"
  | "AGENT_NOT_INSTALLED"
  | "KIND_NOT_SUPPORTED"
  | "ITEM_NOT_FOUND"
  | "ITEM_EXISTS"
  | "ITEM_LOCKED"
  | "NOT_EDITABLE"
  | "NOT_TOGGLEABLE"
  | "NOT_DELETABLE"
  | "INVALID_NAME"
  | "INVALID_ITEM"
  | "PROFILE_CONFLICT"
  | "CONFIG_UNREADABLE"
  | "STASH_CONFLICT"
  | "AGENT_CLI_FAILED"
  | "WRITE_VERIFY_FAILED"
  | "IMPORT_NOT_FOUND"
  | "IMPORT_FAILED"
  | "UPLOAD_TOO_LARGE"
  | "AGENT_PROFILE_ERROR";

/** Every refusal: `{error: {code, message}}` (the workflow routes' shape). */
export interface AgentProfileErrorBody {
  error: { code: AgentProfileErrorCode; message: string };
}

// ---------------------------------------------------------------------------
// Field catalogues (shared by the editors and the daemon's validation)
// ---------------------------------------------------------------------------

export type ProfileFieldType = "string" | "text" | "boolean" | "number" | "string-list";

export interface ProfileFieldSpec {
  key: string;
  label: string;
  type: ProfileFieldType;
  required?: boolean;
  placeholder?: string;
  help?: string;
}

/** Skill and command names: lowercase words joined by hyphens, ≤ 64 (the strictest of the four CLIs). */
export const PROFILE_SKILL_NAME_PATTERN = /^[a-z0-9]+(-[a-z0-9]+)*$/;
export const PROFILE_SKILL_NAME_MAX = 64;
/** Grok's MCP server name rule, the strictest of the four; applied to every agent. */
export const PROFILE_MCP_NAME_PATTERN = /^[A-Za-z_][A-Za-z0-9_-]*$/;
export const PROFILE_MCP_NAME_MAX = 64;
/** A command's path: one optional directory level (`git/pr`), each segment a skill-style name. */
export const PROFILE_COMMAND_NAME_PATTERN = /^[a-z0-9]+(-[a-z0-9]+)*(\/[a-z0-9]+(-[a-z0-9]+)*)?$/;

export function isValidMcpServerName(name: string): boolean {
  return name.length <= PROFILE_MCP_NAME_MAX && PROFILE_MCP_NAME_PATTERN.test(name) && !name.endsWith("_");
}

export function isValidSkillName(name: string): boolean {
  return name.length <= PROFILE_SKILL_NAME_MAX && PROFILE_SKILL_NAME_PATTERN.test(name);
}

export function isValidCommandName(name: string): boolean {
  return name.length <= PROFILE_SKILL_NAME_MAX * 2 + 1 && PROFILE_COMMAND_NAME_PATTERN.test(name);
}

const NAME: ProfileFieldSpec = { key: "name", label: "Name", type: "string", required: true };
const DESCRIPTION: ProfileFieldSpec = {
  key: "description",
  label: "Description",
  type: "text",
  required: true,
  help: "What it does and when to use it — the agent reads this to decide."
};

/** The frontmatter fields the editor shows per agent and kind; any other key on disk is kept untouched. */
export const PROFILE_FRONTMATTER_FIELDS: Record<
  AgentProfileAgentId,
  Partial<Record<"skill" | "command", readonly ProfileFieldSpec[]>>
> = {
  claude: {
    skill: [
      NAME,
      DESCRIPTION,
      { key: "when_to_use", label: "When to use", type: "text" },
      { key: "argument-hint", label: "Argument hint", type: "string", placeholder: "[issue-number]" },
      { key: "allowed-tools", label: "Allowed tools", type: "string", placeholder: "Read, Grep, Bash(git *)" },
      { key: "model", label: "Model", type: "string" },
      { key: "disable-model-invocation", label: "Only when invoked by name", type: "boolean" },
      { key: "user-invocable", label: "Show in the / menu", type: "boolean" }
    ],
    command: [
      { ...DESCRIPTION, required: false },
      { key: "argument-hint", label: "Argument hint", type: "string" },
      { key: "allowed-tools", label: "Allowed tools", type: "string" },
      { key: "model", label: "Model", type: "string" },
      { key: "disable-model-invocation", label: "Only when invoked by name", type: "boolean" }
    ]
  },
  codex: {
    skill: [NAME, DESCRIPTION],
    command: [
      { ...DESCRIPTION, required: false },
      { key: "argument-hint", label: "Argument hint", type: "string" }
    ]
  },
  grok: {
    skill: [
      NAME,
      DESCRIPTION,
      { key: "when-to-use", label: "When to use", type: "text" },
      { key: "argument-hint", label: "Argument hint", type: "string" },
      { key: "allowed-tools", label: "Allowed tools", type: "string" },
      { key: "model", label: "Model", type: "string" },
      { key: "disable-model-invocation", label: "Only when invoked by name", type: "boolean" },
      { key: "user-invocable", label: "Show in the / menu", type: "boolean" }
    ],
    command: [
      { ...DESCRIPTION, required: false },
      { key: "argument-hint", label: "Argument hint", type: "string" }
    ]
  },
  opencode: {
    skill: [
      NAME,
      DESCRIPTION,
      { key: "license", label: "License", type: "string" },
      { key: "compatibility", label: "Compatibility", type: "string" }
    ],
    command: [
      { ...DESCRIPTION, required: false },
      { key: "agent", label: "Agent", type: "string", placeholder: "build" },
      { key: "model", label: "Model", type: "string" },
      { key: "subtask", label: "Run as a subtask", type: "boolean" }
    ]
  }
};

/** The per-agent, non-secret MCP fields under the editor's "Advanced" disclosure. */
export const MCP_ADVANCED_FIELDS: Record<AgentProfileAgentId, readonly ProfileFieldSpec[]> = {
  claude: [{ key: "timeout", label: "Timeout (ms)", type: "number" }],
  codex: [
    { key: "startup_timeout_sec", label: "Startup timeout (s)", type: "number" },
    { key: "tool_timeout_sec", label: "Tool timeout (s)", type: "number" },
    { key: "enabled_tools", label: "Only these tools", type: "string-list" },
    { key: "disabled_tools", label: "Never these tools", type: "string-list" },
    { key: "bearer_token_env_var", label: "Bearer token env var", type: "string" },
    { key: "required", label: "Fail the session if it cannot start", type: "boolean" }
  ],
  grok: [
    { key: "startup_timeout_sec", label: "Startup timeout (s)", type: "number" },
    { key: "tool_timeout_sec", label: "Tool timeout (s)", type: "number" },
    { key: "bearer_token_env_var", label: "Bearer token env var", type: "string" }
  ],
  opencode: [{ key: "timeout", label: "Timeout (ms)", type: "number" }]
};

/** The fields of a Codex or Grok MCP server that name environment variables the CLI reads for it. */
const MCP_ENV_REF_FIELDS = ["bearer_token_env_var", "env_http_headers", "env_vars"] as const;

/** The environment variable names an MCP server's config table, or its `advanced` settings, refers to. */
export function mcpEnvRefs(config: Record<string, unknown>): string[] {
  return MCP_ENV_REF_FIELDS.flatMap((field) => {
    const value = config[field];
    const names: unknown[] = typeof value === "object" && value !== null ? Object.values(value) : [value];
    return names.filter((name): name is string => typeof name === "string");
  });
}

/** The MCP transports each agent accepts. */
export const MCP_TRANSPORTS: Record<AgentProfileAgentId, readonly McpTransport[]> = {
  claude: ["stdio", "http", "sse"],
  codex: ["stdio", "http"],
  grok: ["stdio", "http", "sse"],
  opencode: ["stdio", "http"]
};

/** The hook events each agent fires (the editor's list; the daemon refuses any other). */
export const PROFILE_HOOK_EVENTS: Partial<Record<AgentProfileAgentId, readonly string[]>> = {
  claude: [
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Notification",
    "Stop",
    "SubagentStop",
    "PreCompact"
  ],
  codex: [
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "Interrupt"
  ],
  grok: [
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionDenied",
    "Notification",
    "Stop",
    "StopFailure",
    "StopCancelled",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact"
  ]
};

/**
 * Events whose matcher every agent ignores: the editor hides the matcher field
 * for them. SessionEnd and Notification keep theirs (Codex hashes a SessionEnd
 * matcher into its hook trust; Claude matches Notification by type).
 */
export const PROFILE_HOOK_EVENTS_WITHOUT_MATCHER: readonly string[] = ["UserPromptSubmit", "Stop", "Interrupt"];

// ---------------------------------------------------------------------------
// Approval-card reads
// ---------------------------------------------------------------------------
//
// What an `edit_agent_profile` approval card reads: an item's files in full, an import scan's
// picked items in full with the repository's commit, and a marketplace plugin's contents,
// `provides` and commit — each with SHA-256 content hashes the card pins and the write
// re-verifies (`PREVIEW_STALE`). Both transports, bearer on HTTP, except the socket-only
// daemon-pointing check.
//
// What is and is not guaranteed about secrets:
// - The values of the agents' OWN MCP servers (env, headers in their config files) never appear in
//   these responses; `provides.mcpServers` names a plugin's env/header KEYS only.
// - File contents ARE returned in full — an item's files, an import's files, a plugin's files —
//   whatever they hold, because the card must show what will be installed. A file a plugin or a
//   repository ships with a credential in it (a `.mcp.json` header) is shown as it is.
// - The daemon-pointing check's REQUEST carries candidate values (it is socket-only); its
//   response is the reason alone.

/** One file a preview shows. `text` is present for a UTF-8 text file (no NUL) within the read cap. */
export interface ProfilePreviewFile {
  /** Relative to the item's (plugin's, candidate's) directory, `/`-separated. */
  path: string;
  size: number;
  sha256: string;
  /** `executable`: exec bit, shebang, or ELF / Mach-O / PE magic; `binary`: not UTF-8 text; `symlink`: never followed. */
  flag?: "binary" | "executable" | "symlink";
  /** A symlink's target text. */
  target?: string;
  text?: string;
}

/** A directory's files, or `complete: false` when it holds more than the read caps allow. */
export interface ProfilePreviewTree {
  files: ProfilePreviewFile[];
  complete: boolean;
}

/** `GET agentProfilePreviewRoutes.itemFiles(agent, id)`: a skill's, command's or installed plugin's files, read now. */
export interface ProfileItemFilesResponse extends ProfilePreviewTree {
  itemId: string;
  revision: string;
  /** An installed plugin: what it ships (as {@link ProfilePluginPreviewResponse.provides}); absent when the plugin is one file. */
  provides?: ProfilePluginPreviewResponse["provides"];
  /** An installed plugin whose files cannot be read (its cache is missing or empty): why. `files` is then empty. */
  unreadable?: string;
}

/** `GET agentProfilePreviewRoutes.importDetail(agent, importId)`: what a scan found, in full. */
export interface ProfileImportDetailResponse {
  importId: string;
  /** Git scans: the URL with any credentials replaced by `***`; uploads: the file name. */
  source: { type: "git"; url: string; ref?: string; commit: string | null } | { type: "upload"; name: string };
  /**
   * Each candidate as it will be imported: its main document (`SKILL.md` / the command file) with
   * the frontmatter already mapped for the target agent; `notes` name what the mapping dropped.
   */
  candidates: (ProfilePreviewTree & {
    ref: string;
    kind: "skill" | "command";
    name: string;
    exists: boolean;
    notes?: string[];
    /**
     * `?onConflict=keep-both`: the name the import will write (`name` itself when free); the shown
     * `SKILL.md` carries it. Computed in pick order (`?picks=`, JSON) over `?taken=`, as the import
     * writes them one after another; only picked candidates carry it when `picks` is given.
     */
    writtenName?: string;
  })[];
}

/** One MCP server a plugin ships: its command line or URL, and its env / header KEYS. */
export interface ProfilePluginMcpServer {
  name: string;
  command?: string;
  args?: string[];
  url?: string;
  envKeys: string[];
  headerKeys: string[];
}

export interface ProfilePluginHook {
  event: string;
  matcher?: string;
  command: string;
}

/** `GET agentProfilePreviewRoutes.pluginPreview(agent, marketplace, plugin)`. */
export interface ProfilePluginPreviewResponse {
  marketplace: string;
  plugin: string;
  version?: string;
  /** The commit the marketplace checkout is at; null when it is not a git checkout. */
  commit: string | null;
  /**
   * The plugin's directory does not lie inside the marketplace checkout (realpaths): its files are
   * shown, but `commit` does not pin them.
   */
  outsideCheckout?: boolean;
  /**
   * `local`: the plugin's files as they will be installed. `remote`: the marketplace names a
   * source outside its checkout (fetched by the CLI at install). `unavailable`: this agent's
   * marketplaces cannot be inspected before installing.
   */
  source:
    | ({ type: "local" } & ProfilePreviewTree)
    | { type: "remote"; description: string }
    | { type: "unavailable"; reason: string };
  provides: {
    skills: string[];
    commands: string[];
    agents: string[];
    hooks: ProfilePluginHook[];
    mcpServers: ProfilePluginMcpServer[];
  };
}

/**
 * `POST` (socket-only): would this MCP definition reach this daemon's `/mcp`? The values may hold
 * a credential: the daemon compares them with its verifier and answers the reason only.
 * `envRefs`: names of environment variables the server's credential is read from ({@link mcpEnvRefs}).
 * `id`: the item's current values (read daemon-side) are checked too. `transportSwitched`: the item
 * moves between stdio and remote, so of its current values only its environment references remain.
 * `replaced`: what an update writes over or removes, so the item's current values there are left out.
 */
export const DAEMON_MCP_SERVERS_CHECK_ROUTE = "/api/agent-profile/daemon-mcp-servers/check";

/** The parts of an MCP item an update replaces: the keys of its maps it names, and its arguments and command. */
export interface DaemonMcpReplaced {
  env?: string[];
  headers?: string[];
  advanced?: string[];
  args?: boolean;
  command?: boolean;
}

export interface DaemonMcpCheckRequest {
  agent: AgentProfileAgentId;
  id?: string;
  name: string;
  url?: string;
  values?: string[];
  envRefs?: string[];
  transportSwitched?: boolean;
  replaced?: DaemonMcpReplaced;
}

export interface DaemonMcpCheckResponse {
  reason: DaemonPointingReason | null;
}

/**
 * Names an earlier change of the same `edit_agent_profile` batch writes first, by kind: a later
 * keep-both counts them as taken, as they will be on disk by then. Sent as the `taken` query
 * parameter, JSON-encoded.
 */
export type ProfileTakenNames = Partial<Record<"mcp" | "skill" | "command", string[]>>;

/** `GET agentProfilePreviewRoutes.keepBothName(agent)?kind=&name=[&taken=]`: what a keep-both create lands on, by the agent's own naming. */
export interface ProfileKeepBothNameResponse {
  name: string;
}

/** `GET agentProfilePreviewRoutes.copyPreview(agent, id)?toAgent=&onConflict=[&taken=]`: the item as the copy will write it. */
export interface ProfileCopyPreviewResponse {
  itemId: string;
  revision: string;
  kind: "mcp" | "skill" | "command";
  /** The name it is written under on the target (converted; keep-both suffix applied). */
  name: string;
  /** A skill's or command's files as written there (a skill's `SKILL.md` carries `name`); absent for an MCP server. */
  tree?: ProfilePreviewTree;
  /** What the conversion changed or dropped. */
  notes: string[];
}

export const agentProfilePreviewRoutes = {
  /** Query: `kind`, `name`. */
  keepBothName: (agent: AgentProfileAgentId): string => `${agentPath(agent)}/names/keep-both`,
  /** Query: `toAgent`, `onConflict`. */
  copyPreview: (agent: AgentProfileAgentId, id: string): string => `${agentPath(agent)}/items/${encodeURIComponent(id)}/copy-preview`,
  itemFiles: (agent: AgentProfileAgentId, id: string): string => `${agentPath(agent)}/items/${encodeURIComponent(id)}/files`,
  importDetail: (agent: AgentProfileAgentId, importId: string): string => `${agentPath(agent)}/imports/${encodeURIComponent(importId)}`,
  pluginPreview: (agent: AgentProfileAgentId, marketplace: string, plugin: string): string =>
    `${agentPath(agent)}/marketplaces/${encodeURIComponent(marketplace)}/plugins/${encodeURIComponent(plugin)}`
} as const;
