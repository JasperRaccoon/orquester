/**
 * Agent chat — the adapter-facing contracts (spec §4.1, §4.3, §4.4, §4.6).
 *
 * Ported from T3 Code (MIT): `packages/contracts/src/provider.ts`,
 * `packages/contracts/src/model.ts`, `packages/contracts/src/server.ts`,
 * `apps/server/src/provider/Services/ProviderAdapter.ts`.
 *
 * NOTE on `RuntimeMode`: `@orquester/api` already exports a `RuntimeMode`
 * meaning the *client platform* ("desktop-local" | …). T3's `RuntimeMode` is
 * the *permission* mode, and this design uses T3's name. Both live here: the
 * root barrel `@orquester/api` re-exports this one as **`AgentRuntimeMode`**
 * (the platform type keeps the bare name there); importing from
 * `@orquester/api/agent-chat` gives you T3's spelling.
 */

import type { ProviderUsageLimits } from "./runtime-events.ts";

export type AgentAdapterId = "claude" | "codex" | "opencode" | "grok" | "antigravity";

// ---------------------------------------------------------------------------
// Modes (§4.4)
// ---------------------------------------------------------------------------

/**
 * Permission mode, expressed as launch configuration by every provider — which
 * is why changing it restarts the session (§3.4).
 *
 * *T3: `packages/contracts/src/orchestration.ts:128-135` — the same four modes
 * and the same `full-access` default.*
 */
export type RuntimeMode = "approval-required" | "auto-accept-edits" | "auto" | "full-access";

/** Alias under which the root `@orquester/api` barrel exports {@link RuntimeMode}. */
export type AgentRuntimeMode = RuntimeMode;

export const RUNTIME_MODES: readonly RuntimeMode[] = [
  "approval-required",
  "auto-accept-edits",
  "auto",
  "full-access"
] as const;

/**
 * §4.4. `full-access` matches both T3 and what every terminal launcher in the
 * catalog always did (`--dangerously-skip-permissions`, `--yolo`): a chat tab
 * must not be more restrictive than the tab it replaced. The launcher chips
 * remember a narrower pick per agent (`runtimeModeByAgent`).
 */
export const DEFAULT_RUNTIME_MODE: RuntimeMode = "full-access";

/** Ask before authorizing Antigravity tools unless the user chooses another mode. */
export function defaultRuntimeModeFor(refId: string): RuntimeMode {
  return refId === "agy" ? "approval-required" : DEFAULT_RUNTIME_MODE;
}

export const ANTIGRAVITY_ACP_ARGS = ["acp", "--gemini-dir", ".gemini-orquester"] as const;
export const ANTIGRAVITY_LOGIN = `agy ${ANTIGRAVITY_ACP_ARGS.join(" ")} --login`;

/**
 * Plan mode is a PER-TURN field and never restarts anything (§3.4). It is
 * client-local per thread (§6.2) and re-sent with every `/turn`.
 *
 * *T3: `orchestration.ts:136-138` (`ProviderInteractionMode`).*
 */
export type InteractionMode = "default" | "plan";

export const DEFAULT_INTERACTION_MODE: InteractionMode = "default";

// ---------------------------------------------------------------------------
// Model selection (§4.1)
// ---------------------------------------------------------------------------

/** *T3: `packages/contracts/src/model.ts:10-15`.* */
export interface ProviderOptionChoice {
  id: string;
  label: string;
  description?: string;
  isDefault?: boolean;
}

/** *T3: `model.ts:24-30`.* */
export interface SelectProviderOptionDescriptor {
  id: string;
  label: string;
  description?: string;
  type: "select";
  options: ProviderOptionChoice[];
  currentValue?: string;
}

/** *T3: `model.ts:33-37`.* */
export interface BooleanProviderOptionDescriptor {
  id: string;
  label: string;
  description?: string;
  type: "boolean";
  currentValue?: boolean;
}

/**
 * The model-selection options schema (§4.1). Descriptor ids in use: Claude
 * `effort`, `thinking`, `fastMode`; Codex `effort` (a plain string, not an
 * enum) and `serviceTier`; OpenCode `variant` (labelled "Reasoning") and
 * `agent`; Grok `reasoningEffort`, carried as ACP `_meta`; Antigravity `thought_level`.
 */
export type ProviderOptionDescriptor =
  | SelectProviderOptionDescriptor
  | BooleanProviderOptionDescriptor;

export type ProviderOptionSelectionValue = string | boolean;

/** *T3: `model.ts:49-52`.* */
export interface ProviderOptionSelection {
  id: string;
  value: ProviderOptionSelectionValue;
}

/** *T3: `model.ts:125-127` (`ModelCapabilities`).* */
export interface ModelCapabilities {
  optionDescriptors?: ProviderOptionDescriptor[];
}

/**
 * What a thread is pinned to (§4.1). A **deep-equality** change of this whole
 * object restarts a Claude session (§3.4); other adapters apply it live.
 *
 * `instanceId` is the routing key — in Orquester the registry `refId` plus the
 * account that owns the session. It is optional so a bare model slug still
 * decodes.
 *
 * *T3: `orchestration.ts:93-126` (`ModelSelection`).*
 */
export interface ModelSelection {
  instanceId?: string;
  model: string;
  options?: ProviderOptionSelection[];
}

// ---------------------------------------------------------------------------
// Attachments (§4.1 input bounds — stated once, referenced everywhere)
// ---------------------------------------------------------------------------

/** `input` is one flat string, trimmed, ≤ this many characters. */
export const MAX_TURN_INPUT_CHARS = 120_000;
/** Bound the number of uploaded references per turn or question. Adapters decide which to inline. */
export const MAX_TURN_ATTACHMENTS = 100;
/** Images must match `^image/` and be ≤ 10 MiB. */
export const MAX_TURN_IMAGE_BYTES = 10 * 1024 * 1024;
/** Files ≤ 50 MiB. */
export const MAX_TURN_FILE_BYTES = 50 * 1024 * 1024;

/** gif/jpeg/png/webp only (§4.1). */
export const SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES = [
  "image/gif",
  "image/jpeg",
  "image/png",
  "image/webp"
] as const;

export type SupportedAttachmentImageMimeType =
  (typeof SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES)[number];

/**
 * References only — never bytes and never a data URL (§6.3). Resolved by the
 * host against the thread's `attachments/` dir. The third arm is a deliberate
 * forward-compat catch-all so a newer producer cannot break an older decoder.
 *
 * `path` is the attachment's absolute path on the host, answered by the
 * **upload** so the composer can name the file in the prompt exactly as the
 * terminal-era upload typed it into the PTY (§7.4). It is a courtesy of that
 * one reply and nothing more: the host's command validation rebuilds every ref
 * from `{type, id, name, mimeType, sizeBytes}` (`validate.ts`), so no command
 * body reaches an adapter with it and no event ever carries it. An older host
 * still draining after a deploy answers without it, which is why it is
 * optional and why a composer must treat its absence as "nothing to insert".
 *
 * *T3: `orchestration.ts:302-372` (`ChatAttachment`).*
 */
export type AttachmentRef =
  | { type: "image"; id: string; name: string; mimeType: string; sizeBytes: number; path?: string }
  | { type: "file"; id: string; name: string; mimeType?: string; sizeBytes: number; path?: string }
  | { type: "unknown"; id: string; name: string; mimeType?: string; sizeBytes?: number };

/**
 * The composer-chip record set persisted beside a user message for re-render
 * only (§4.1). `@file` references are flattened into `input`; this binds
 * attachments by id and never holds bytes.
 */
export interface ComposerContextRecord {
  kind: "file" | "attachment" | "selection" | "element" | string;
  label: string;
  /** Absolute path for a file chip; attachment id for an attachment chip. */
  ref?: string;
}

// ---------------------------------------------------------------------------
// Account homes (§3.1, §5.1, §5.2)
// ---------------------------------------------------------------------------

/**
 * Which home dir a thread's provider child runs under. Mirrors
 * `AgentConversationHome` in the existing resume picker (§5.3).
 */
export type AccountHomeKind = "system" | "account";

/**
 * Resolved account home handed to `startSession` (§4.1).
 *
 * Ambiguity resolved here: §5.2's persisted `chat.home` field is only the
 * {@link AccountHomeKind}; the adapter additionally needs the absolute dir, so
 * `path` lives on this runtime shape and is **host-side only** — it is never
 * put on the wire (a host path is not a client concern, and §3.1 requires the
 * value to be already absolute because nothing expands `~` for a child).
 */
export interface AccountHome {
  kind: AccountHomeKind;
  /** Managed agent-account id — set only when `kind` is `"account"`. */
  accountId?: string;
  /** Absolute path of the home dir. Host-side only. */
  path: string;
}

// ---------------------------------------------------------------------------
// Sessions (§4.1)
// ---------------------------------------------------------------------------

/**
 * The five states `session.state.changed` carries. `idle` exists only on the
 * thread head (§5.1), for a thread that has no session yet.
 */
export type ProviderSessionStatus = "starting" | "ready" | "running" | "stopped" | "error";

/**
 * The whole session record `startSession` returns — not just a cursor (§4.1).
 *
 * *T3: `packages/contracts/src/provider.ts:35-51`.*
 */
export interface ProviderSession {
  threadId: string;
  status: ProviderSessionStatus;
  runtimeMode: RuntimeMode;
  cwd?: string;
  model?: string;
  /**
   * Adapter-owned resume blob — `unknown` by contract, and the only thing
   * persisted for resume. Codex `{threadId}`; OpenCode and Grok
   * `{schemaVersion: 1, sessionId}`; Claude `{threadId, resume, resumeSessionAt,
   * turnCount, turnStartMessageIds[]}`. A cursor that fails its own shape check
   * means "no resume", never an error.
   */
  resumeCursor?: unknown;
  activeTurnId?: string;
  createdAt: string;
  updatedAt: string;
  lastError?: string;
}

/** *T3: `ProviderAdapter.ts:57-60`.* */
export interface ProviderThreadTurnSnapshot {
  id: string;
  /** Opaque provider items. */
  items: unknown[];
}

/**
 * Used to reconcile after a restart without replaying a transcript into the
 * provider (§4.1).
 *
 * *T3: `ProviderAdapter.ts:62-65` (`ProviderThreadSnapshot`).*
 * Not to be confused with {@link import("./thread.ts").ThreadSnapshotPayload},
 * the §6.3 read.
 */
export interface ThreadSnapshot {
  threadId: string;
  turns: ProviderThreadTurnSnapshot[];
}

// ---------------------------------------------------------------------------
// Capabilities (§4.1)
// ---------------------------------------------------------------------------

/**
 * How the host runs manual context compaction for an adapter (§4.1). Native
 * adapters (Codex, OpenCode) expose a start call and must emit a compacted
 * thread state when they finish; slash-command adapters (Claude, Grok) get the
 * command sent as an ordinary turn.
 *
 * *T3: `ProviderAdapter.ts:35-43`.*
 */
export type ProviderCompaction =
  | { type: "native" }
  | { type: "slash-command"; command: `/${string}` };

/** A goal-chip action (goals §4.5, §8.2). */
export type GoalAction = "continue" | "pause" | "resume" | "clear";

/**
 * How an adapter surfaces its provider's goal (goals §4.5). Claude
 * `{command:"provider", actions:["continue","clear"], continuesAcrossTurns:false}`;
 * Codex `{command:"host", actions:["pause","resume","clear"],
 * continuesAcrossTurns:true}`; Grok `{command:"provider",
 * actions:["resume","clear"], continuesAcrossTurns:false}`.
 */
export interface AdapterGoalSupport {
  /** "provider": `/goal …` is forwarded verbatim (Claude, Grok). "host": the host parses it (Codex). */
  command: "provider" | "host";
  /** Chip actions this provider honours (goals §8.2). */
  actions: readonly GoalAction[];
  /** The provider starts turns by itself while a goal is active (Codex). */
  continuesAcrossTurns: boolean;
}

/** Every {@link GoalAction}, in the spec's order — what {@link parseGoalSupport} keeps. */
export const GOAL_ACTIONS = [
  "continue",
  "pause",
  "resume",
  "clear"
] as const satisfies readonly GoalAction[];

/**
 * `capabilities.goals` read field-wise (goals §4.5; §9's additive rule, from
 * the reading side): `null` when it is absent or does not read — a provider
 * row from an older host, or a mistyped one — else the block with only the
 * actions this build knows. A snapshot is not trusted input just because our
 * own host sent it: a surviving host runs older code. The client's provider
 * repair and the MCP's catalogue both read it through here.
 */
export function parseGoalSupport(value: unknown): AdapterGoalSupport | null {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    return null;
  }
  const { command, actions, continuesAcrossTurns } = value as Record<string, unknown>;
  if (
    (command !== "provider" && command !== "host") ||
    !Array.isArray(actions) ||
    typeof continuesAcrossTurns !== "boolean"
  ) {
    return null;
  }
  return {
    command,
    actions: GOAL_ACTIONS.filter((action) => actions.includes(action)),
    continuesAcrossTurns
  };
}

/**
 * §4.1. Two of these are presentation flags in T3
 * (`packages/contracts/src/server.ts:199-201`); Orquester folds both onto the
 * adapter's capabilities, since one adapter serves one provider.
 */
export interface AdapterCapabilities {
  sessionModelSwitch: "in-session" | "unsupported";
  /** Codex. Starts a resumed turn with no synthetic user prompt (§3.3). */
  promptlessTurnContinuation?: boolean;
  /**
   * Absent means FALSE: "rewind to here" is withheld. The client's provider
   * repair fills a missing flag from `FALLBACK_CAPABILITIES`
   * (`packages/ui/src/lib/agent-chat/providers.ts`), and the MCP's
   * `supportsFrom` reports `rollback: false`. Every adapter declares it;
   * Grok's is false (§5.5 step 2 refuses before any write). The host's own
   * refusal, `assertRollbackSupported`, goes by adapter id, not this flag.
   */
  supportsConversationRollback?: boolean;
  /**
   * The provider can resume a conversation that is already open elsewhere by
   * **forking** it (Claude's `forkSession`), so two tabs never advance one
   * cursor. Absent means it cannot: §6.1 then refuses the resume rather than
   * silently opening a fresh thread the user believes is their old one.
   */
  supportsSessionFork?: boolean;
  /** Gates the composer chip (§7.4). */
  showPlanModeToggle: boolean;
  /**
   * Lets the status line reserve the
   * meter's space before the first `thread.token-usage.updated` (§7.6).
   */
  reportsContextWindow: boolean;
  compaction: ProviderCompaction;
  /**
   * The provider can move a running tool call to the background on the user's
   * request (the `/background` command — Ctrl+B in the Claude terminal, the
   * SDK's `backgroundTasks` control). Absent means no: the live tool row then
   * offers no such button.
   */
  supportsBackgroundTasks?: boolean;
  /**
   * The provider can stop ONE live background task — a workflow run, a
   * subagent, a background shell — and leave the rest running (the
   * `/task/stop` command; Claude's `stop_task` control). Absent means no: the
   * roster then offers no per-task Stop, and the liveness banner's Stop — the
   * whole fleet — is the only one. A host that predates the command never
   * reports it, so a client never offers what that host would 404.
   */
  supportsTaskStop?: boolean;
  /**
   * A subagent's approval takes the user's own words as its denial — Claude's
   * deny `message`, OpenCode's reject `message` — so a message sent over it
   * (a redirect, `TurnCommandBody.declineApprovals`) goes to the subagent that
   * asked rather than being steered into the main agent, which never sees the
   * subagent's question (T3 `b7e802bd`). Absent means no (Codex, Grok: their
   * approval replies carry no text).
   */
  approvalFeedbackToSubagents?: boolean;
  /**
   * When a background task the parent launched — a subagent, a background shell, a monitor —
   * ends while no turn runs, the provider starts a turn BY ITSELF to hand the agent its result
   * (Claude's woken parent, Grok's `subagent-completed-…`/`task-completed-…` prompts, OpenCode's
   * woken reply). The host then holds such a completion as a pending wake
   * (`ThreadHead.pendingWake`) until a turn starts. Absent means no (Codex: a collab child's
   * result is read by the parent inside its own turn).
   */
  wakesOnBackgroundCompletion?: boolean;
  /**
   * A background shell or monitor the agent started outlives every end of its session the user
   * did not ask for — a host stop, a restart, a crash: the CLI runs it in a process session of its
   * own, which neither the CLI's exit nor the host lifeline's group kill reaches, and its closing
   * row says so (`leftRunning`). Only the user's end of the session stops it (Grok). A restart
   * therefore never counts such work as stopped: it is not named to the agent as something to
   * restart, and alone it never wakes the agent (host updates spec 2026-11-01 R2, R3). Absent
   * means no: an end of the session ends its background shells too.
   */
  backgroundShellsOutliveSession?: boolean;
  /**
   * The provider's goal surface (goals §4.5). Absent means none: no chip, no
   * tab marker, no goal state (OpenCode).
   */
  goals?: AdapterGoalSupport;
}

// ---------------------------------------------------------------------------
// Provider snapshot (§4.1, §4.6.1, §6.3)
// ---------------------------------------------------------------------------

/** Never a credential (§6.3). *T3: `server.ts:61-66`.* */
export interface ProviderAuth {
  status: "authenticated" | "unauthenticated" | "unknown";
  type?: string;
  label?: string;
  email?: string;
}

/** *T3: `server.ts:69-80` (`ServerProviderModel`).* */
export interface ProviderModel {
  slug: string;
  name: string;
  shortName?: string;
  subProvider?: string;
  isDefault?: boolean;
  isLegacy?: boolean;
  capabilities: ModelCapabilities | null;
  /**
   * The model's context window in tokens, when the provider's catalogue states one (OpenCode's
   * `limit.context`, Grok's `totalContextTokens`). Absent means unknown; a handoff into the model
   * then assumes `HANDOFF_FALLBACK_CONTEXT_WINDOW` (`handoff.ts`).
   */
  contextWindow?: number;
  /**
   * Set when this model's autocompact limit can be chosen (`AgentPrefs.autoCompactLimits`). `key`
   * is the id the limit is stored under: two rows that run the same model share it. The most
   * tokens the CLI lets the model fill and what it uses by itself, when the catalogue says.
   */
  autoCompact?: { key: string; maxTokens?: number; defaultTokens?: number };
}

/** `input.hint` is the only argument metadata that exists (§4.6.1). */
export interface SlashCommand {
  name: string;
  description?: string;
  input?: { hint: string };
}

/**
 * §4.6.1 / §4.6.8. The last two flags are inverse:
 * `userInvocationOnly` means the composer MUST offer it under `/` (the agent
 * cannot start it); `userInvocable: false` means it must NOT.
 */
export interface Skill {
  name: string;
  path: string;
  enabled: boolean;
  description?: string;
  shortDescription?: string;
  displayName?: string;
  scope?: "user" | "project" | "plugin" | "bundled" | (string & {});
  userInvocationOnly?: boolean;
  userInvocable?: boolean;
}

/**
 * Per-cwd overlay of the machine-level catalog (§4.6.4). A cwd is probed once,
 * at most 16 are retained per provider, and a probe that comes back empty
 * never blanks a non-empty cached list.
 */
export interface WorkspaceSnapshot {
  cwd: string;
  checkedAt: string;
  slashCommands: SlashCommand[];
  skills: Skill[];
}

/** *T3: `server.ts:158-166`.* */
export interface ProviderVersionAdvisory {
  status: "unknown" | "current" | "behind_latest";
  currentVersion: string | null;
  latestVersion: string | null;
  updateCommand: string | null;
  canUpdate: boolean;
  checkedAt: string | null;
  message: string | null;
}

/**
 * One adapter's snapshot, produced by one `refresh()` call — never two (§4.1).
 * Probes never authenticate and never open a real session (§6.3).
 *
 * *T3: `packages/contracts/src/server.ts:188-239` (`ServerProvider`).*
 */
export interface ProviderSnapshot {
  /** Adapter id. */
  id: AgentAdapterId;
  /** Registry ids served by this adapter. */
  refIds: string[];
  installed: boolean;
  version: string | null;
  status: "ready" | "degraded" | "error" | "unknown";
  message?: string;
  auth: ProviderAuth;
  checkedAt: string;
  models: ProviderModel[];
  slashCommands: SlashCommand[];
  /**
   * Per-provider empty-state copy for the `/` menu, when an empty
   * `slashCommands` is a **known gap** rather than a failed probe — Codex has
   * no command-catalog RPC at all (§4.6.2 "differs": *"rather than letting an
   * empty list read as a failed probe"*). Absent means the generic empty state.
   */
  commandCatalogNote?: string;
  skills: Skill[];
  workspaceSnapshots?: WorkspaceSnapshot[];
  /** Absent when the adapter has no notion of subscription usage. */
  usageLimits?: ProviderUsageLimits;
  versionAdvisory?: ProviderVersionAdvisory;
  /**
   * The client cannot render without this: `showPlanModeToggle` gates the
   * composer chip, `supportsConversationRollback` decides whether "rewind to
   * here" is offered at all, and `reportsContextWindow` reserves the meter's
   * space (§6.3).
   */
  capabilities: AdapterCapabilities;
}
