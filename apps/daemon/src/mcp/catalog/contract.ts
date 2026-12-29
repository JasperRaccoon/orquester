/**
 * The Orquester tool contract: every tool is defined once, declares its audiences, chat tier, toolset (a
 * grouping tag) and scope claim, and is run only by the executor (`../executor.ts`) — for the external `/mcp`
 * server and the in-chat `orquester` server alike.
 *
 * Types and pure helpers only. This module is reachable from `catalog/index.ts`, which the
 * agent host loads statically: it never imports a daemon service.
 */

import type { z } from "zod";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import type { AdminFamily, ApprovalFamily, ApprovalKind, ApprovalPreviewSection, BoxPathMap, SpendFamily, ToolApprovalGrantScope, ToolsetId, ToolTier } from "@orquester/api";
import { agentAdapterLabel, type AgentAdapterId, type CausedBy, type InteractionMode, type RuntimeMode, type ThreadMessageOrigin, type ThreadReplyMode } from "@orquester/api/agent-chat";
import type { AgentToolGrantQuery, AgentToolGrantRecord } from "@orquester/config";

import type { DaemonApi } from "../daemon-api.ts";
import { ToolError } from "../errors.ts";
import type { SessionSecretRequests } from "../../session-tools/contract.ts";

export type { AdminFamily, ApprovalFamily, ApprovalKind, SpendFamily, ToolsetId };

// ---------------------------------------------------------------------------
// Vocabulary
// ---------------------------------------------------------------------------

/** Who a tool is advertised to: external MCP clients, in-chat agents, or both. */
export type Audience = "external" | "chat";

/** A tool's chat tier. External callers are full trust. */
export type Tier = ToolTier;

// ---------------------------------------------------------------------------
// The caller
// ---------------------------------------------------------------------------

/**
 * Who calls. Derived by the DAEMON — the external transport's authentication, or the chat route's
 * authenticated host request plus the thread's own tab and head — never from arguments.
 */
export type ToolCaller =
  | { kind: "external" }
  | {
      kind: "thread";
      threadId: string;
      /** Its tab title (provenance names it). */
      title: string;
      /** Canonical project root; "" when the chat is bound to no project (every target is then "other"). */
      projectPath: string;
      /** The project's workspace name; "" with no project. */
      workspace: string;
      cwd: string;
      /**
       * How the chat spells paths when its CLI runs in a box that maps host paths (a Windows project
       * box: `C:\orq\…`); absent for a chat on the host or in a POSIX box. Path arguments go
       * through `callerHostPath` (`../addressing.ts`).
       */
      boxPaths?: BoxPathMap;
      /** The project box its CLI runs in (POSIX and Windows alike); absent for a chat on the host. */
      projectBoxId?: string;
      agentId: AgentAdapterId;
      /** Unique per call (the provider's tool-call id where it names one). */
      callId: string;
      /** The chat's permission mode NOW. */
      runtimeMode: RuntimeMode;
      /** Its running turn is in plan mode. */
      planning: boolean;
      /** Its session record, or any lineage ancestor's, is owned by a workflow. */
      workflowOwned: boolean;
      /** The running turn's `causedBy` as `{id: exchangeId, hop}`, or null for a user-authored turn. */
      exchange: { id: string; hop: number } | null;
      /** Resolves true once the call's result reached the host; false when dropped. */
      delivered?: Promise<boolean>;
    };

export type ThreadCaller = Extract<ToolCaller, { kind: "thread" }>;

/** The caller as a card names it: its agent's display name, "An agent" for an external caller. */
export const agentLabel = (caller: ToolCaller): string => (caller.kind === "thread" ? agentAdapterLabel(caller.agentId) : "An agent");

/** The calling chat of a chat tool: the executor never serves one to an external caller (defence in depth). */
export function chatCaller(caller: ToolCaller, tool: string): ThreadCaller {
  if (caller.kind !== "thread") throw new ToolError("TOOL_NOT_FOUND", `${tool} is a chat tool.`);
  return caller;
}

// ---------------------------------------------------------------------------
// Scope
// ---------------------------------------------------------------------------

/** What a call reads or changes, as the gate judges it. Computed by `tool.scope` from the arguments. */
export interface ScopeClaim {
  /** Canonical project paths read or changed (workflows: the whole union). */
  projects: string[];
  /** A workflow temp project not created yet, by workspace. */
  pendingProjects?: { workspace: string }[];
  /**
   * Projects the call reaches that cannot be classified: a server-validated stored path (a saved
   * prompt's first checkout) whose directory is no project any more. Never `own`: a boundary card
   * naming it in every permission mode, never grantable (an Admin call reaching one is
   * cross-project); a workflow-owned caller is refused.
   */
  unknownProjects?: string[];
  /**
   * Workspace-level targets: data a workspace owns outside any of its projects (its own todo lists),
   * by workspace name. The gate classifies each against the caller's workspace — its own, or another
   * (below Full access a card, never a refusal; an Act in another workspace is always a card) —
   * and such a target is outside the caller's project, so an Admin call reaching one is never granted.
   *
   * ONLY for user-visible, undoable data — by analogy with the matrix's Global row (in its own
   * workspace a chat may change it without a card). Anything that affects other projects' sessions or
   * execution — the workspace's git identity, its settings, what its chats or workflows run — is not
   * a workspace target: such a tool is Admin.
   */
  workspaces?: string[];
  /** Sessions read or acted on. */
  sessions: string[];
  /** The read class: `metadata` (lists, status, settings, …) or `content` (transcripts, files, diffs, …). */
  reads: "none" | "metadata" | "content";
  /** Changes Orquester state (plan mode refuses a data-changing Act). */
  writes: boolean;
  /** Sessions the call causes a turn in: the turn policy and the exchange apply to each. */
  causesTurnIn: string[];
  /** Refusal text when a target is not the caller's own child (lineage parent + `agentCreated`). */
  ownChildrenOnly?: string;
  /** What the call does when it targets the caller itself. */
  self?: "allow" | "refuse" | "title-only";
  /** Filesystem paths the call reads or uses as cwd: each must lie inside a project. */
  paths?: string[];
  /**
   * What only `scope`'s own lookup can tell about THIS call (a stored record's state — e.g. whether a
   * saved prompt is agent-made or used by a workflow): read by the tool's `tier(args, scope)` /
   * `adminFamily(args, scope)`. Ignored for a tool whose tier is fixed.
   */
  resolved?: { tier: Tier; adminFamily?: AdminFamily; spendFamily?: SpendFamily };
}

/** What `scope` and `approval` may use: the call context before any approval exists. */
export type ScopeContext = Pick<CallContext, "api" | "signal" | "now" | "caller">;

/** What a tool working on the calling chat alone claims: that chat, itself allowed. */
export function ownChatClaim(ctx: ScopeContext, reads: ScopeClaim["reads"], writes: boolean): ScopeClaim {
  return { projects: [], sessions: ctx.caller.kind === "thread" ? [ctx.caller.threadId] : [], self: "allow", reads, writes, causesTurnIn: [] };
}

// ---------------------------------------------------------------------------
// Approvals — the port is implemented in `agent-tools/approval-port.ts`
// ---------------------------------------------------------------------------

export type GrantQuery = AgentToolGrantQuery;
export type Grant = AgentToolGrantRecord;

/**
 * What a tool's `approval()` returns: the card's content. The executor adds the kind, family,
 * scope projects with their git identities, grant options, deadline, and freezes the arguments.
 */
export interface ApprovalPreview {
  /** One line, composed from structured arguments ("Claude wants to add the skill `x` to Claude Code"). */
  title: string;
  /** For a tool whose `adminFamily` depends on the arguments, the one this call is. */
  family?: AdminFamily;
  /** The scope badge text ("Global — every Claude Code chat"). */
  scopeLabel: string;
  /** The WHOLE preview. Over `TOOL_APPROVAL_FULL_PREVIEW_MAX_BYTES` → `PREVIEW_TOO_LARGE`. */
  sections: ApprovalPreviewSection[];
  /** Masked inputs the card asks for (`{ask: true}` values, workflow secrets). */
  secretFields?: { key: string; label: string }[];
  /**
   * Everything the preview read, frozen: `name -> revision | sha256 | commit`. `run`
   * re-verifies each immediately before writing and refuses `PREVIEW_STALE` on any mismatch.
   */
  pins?: Record<string, string>;
  /** `workflows` family: the workflow acted on (grant coverage). Absent for a create. */
  workflowId?: string;
  /** `workflows` family raised by a saved-prompt edit a workflow references: never grantable. */
  workflowReferencedPrompt?: boolean;
  /**
   * `workflows` family: the OTHER workflows the call runs or wires in (sub-workflows, recursively).
   * A grant covers the call only when the same grant also covers each of them (a grant covers
   * only workflows created or approved in that chat). A grant the user CHOOSES on such a card
   * (`grantChosen`) is made for the workflow AND these, so the card must name each of them.
   */
  childWorkflowIds?: string[];
  /**
   * `workflows` family, update and delete cards: every OTHER workflow that runs `workflowId` as a
   * sub-workflow, directly or through others (the reverse direction; a run changes
   * nothing they run, so run cards carry none). A change to `workflowId` changes what they
   * run, so a grant covers the call only when the same grant covers each of them too, and the card
   * offers a grant only then. Never added to a grant (unlike `childWorkflowIds`).
   */
  callerWorkflowIds?: string[];
  /** This call is never covered by a grant and its card offers none (e.g. a scope member that no longer resolves: fail closed). */
  ungrantable?: boolean;
  /**
   * A second way to approve that also remembers this call in the tool's own records (secrets:
   * "Always allow" adds the command to each secret's allowed commands). The answer reaches `run` as
   * `CallContext.approval.remember`; it is never a grant.
   */
  rememberOption?: { label: string; hint: string };
}

/** One card the executor asks the port to show and wait on. */
export interface ApprovalRequest {
  /*
   * The port re-checks what it can from these (defence in depth; the gate stays authoritative):
   * grant options are narrowed to what the caller's CURRENT traits allow, with
   * `pendingProjects` / `workflowReferencedPrompt` / other projects in `scope` never grantable.
   */
  threadId: string;
  /** The caller's canonical project root ("" when it has none): the project a grant is recorded for. */
  callerProjectPath: string;
  tool: string;
  /** `toolset` cards exist only in records older builds wrote. */
  kind: Exclude<ApprovalKind, "toolset">;
  family: ApprovalFamily;
  title: string;
  scope: { label: string; projects?: { path: string; workspace: string; gitAccountLabel?: string }[] };
  reason?: string;
  /** The whole preview; the port derives the ≤ 64 KiB summary (`summarizeApprovalPreview`). */
  sections: ApprovalPreviewSection[];
  secretFields: { key: string; label: string }[];
  /** `grantOptionsFor(...)` at card time. */
  grantOptions: ToolApprovalGrantScope[];
  /** `workflows` grants: the workflow the approval covers (a create's new id is added after it runs). */
  workflowId?: string;
  /** `cross-project` grants: the target project. */
  targetProjectPath?: string;
  /** `workflows` family raised by a saved-prompt edit a workflow references (`ApprovalPreview`): never grantable. */
  workflowReferencedPrompt?: boolean;
  /** `ScopeClaim.pendingProjects`: workflow temp projects not created yet, by workspace — never grantable. */
  pendingProjects?: { workspace: string }[];
  /** `ScopeClaim.workspaces`: workspace-level data the call reaches (own workspace included) — never grantable. */
  workspaceTargets?: { workspace: string }[];
  /** `ApprovalPreview.rememberOption`: shown as its own button; answered `remember: true`. */
  rememberOption?: { label: string; hint: string };
  /** Resolves once the call's result reached the host (the tool row's outcome `not_delivered` otherwise). */
  delivered?: Promise<boolean>;
}

/**
 * Why a card ended `cancelled`: the waiting call went away (`aborted` — its signal), the chat tab
 * `closed`, or Orquester is `restarting` (shutdown). Absent: unknown (an older port). The card's
 * own deadline is never a cancellation: it ends `timed_out`.
 */
export type ApprovalCancelReason = "aborted" | "closed" | "restarting";

/** How a card ended, for the waiting call. Secrets only on `approved`, for this one write. */
export type ApprovalOutcome =
  | {
      outcome: "approved";
      approvalId: string;
      grantId?: string;
      /** With `grantId`: that grant's reach (the scope the user chose, or the chat grant a create joined). */
      grantScope?: "chat" | "project";
      /** The grant scope the user CHOSE on this card; absent for approve-once (a create joining the chat's grant included). */
      grantChosen?: ToolApprovalGrantScope;
      /**
       * With `grantChosen`, from the real port: the grant is NOT recorded yet. The executor calls this
       * once the post-card gate re-run passed, so a call refused there leaves no grant behind.
       * Resolves the recorded grant (its id may differ from `grantId` when an equal grant appeared
       * meanwhile), or null when none could be (the caller left Full access, the store is read-only):
       * the call then proceeds as approved once. Absent: the grant (if any) is already recorded.
       */
      commitGrant?: () => Promise<{ grantId: string; grantScope: "chat" | "project" } | null>;
      secrets?: Record<string, string>;
      /** The user chose the card's `rememberOption`. */
      remember?: true;
    }
  | { outcome: "denied"; approvalId: string; reason?: string }
  | { outcome: "timed_out"; approvalId: string }
  | { outcome: "cancelled"; approvalId: string; reason?: ApprovalCancelReason };

/** The executor's view of approvals and grants. */
export interface ApprovalPort {
  /** The grant covering a gated call, or null (`findGrant` rules; `lastUsedAt` stamped on a hit). */
  findGrant(query: GrantQuery): Promise<Grant | null>;
  /** Open a card and wait for the user, the deadline or `signal` (→ `cancelled`). */
  request(card: ApprovalRequest, signal: AbortSignal): Promise<ApprovalOutcome>;
  /**
   * After an approved `create_workflow` ran — or, for the sub-workflows a card named, once the grant
   * the user chose on it was recorded (after the post-card re-gate): add the workflow's id to the chat's `workflows`
   * grant named by `grantId` — the approved outcome's `grantId` (the grant the approval created with
   * `grant: "chat"`, or the one the card said the create would join). Called ONLY with that id:
   * approving once never widens a standing grant. A no-op when `grantId` is not that chat's
   * `workflows` chat grant in `callerProjectPath`, or when the caller is no longer `full-access`.
   */
  recordWorkflowInGrant(input: { threadId: string; callerProjectPath: string; workflowId: string; grantId: string }): Promise<void>;
}

// ---------------------------------------------------------------------------
// The call context
// ---------------------------------------------------------------------------

export interface CallContext {
  /** The daemon's own REST API, in-process: every gate the GUI meets applies by construction. */
  api: DaemonApi;
  /** Aborted when the caller goes away; every wait honours it. */
  signal: AbortSignal;
  now(): number;
  caller: ToolCaller;
  /**
   * The claim `scope` returned for this call — what the gate judged (set by the executor; absent
   * where a test builds the context by hand). A tool whose target can move between `scope` and
   * `run` compares against it.
   */
  scope?: ScopeClaim;
  turn: {
    /** The interaction mode of a turn this call causes (plan carries on). */
    interactionMode: InteractionMode;
    /**
     * The text with its provenance header (v2) for a turn this call causes. `senderReachable:
     * false` (with `replyMode: "none"`): the receiver may not message the caller back, and is told so.
     */
    provenance(origin: ThreadMessageOrigin, text: string, replyMode: ThreadReplyMode, opts?: { senderReachable?: boolean }): string;
    /** The `causedBy` of a turn this call causes; absent for external callers' turns. */
    causedBy?: CausedBy;
  };
  /** `request_secret`'s port; absent where none is wired (tests). */
  secretRequests?: SessionSecretRequests;
  /**
   * Set when an OLD agent host called a legacy chat name that the daemon aliases onto this tool
   * (`session-tools/legacy-aliases.ts`) and the alias keeps the old semantics a mapped
   * argument cannot say: `thread_send` with `wait` — `send_message` `reply: "wait"` WITHOUT the
   * queue rule's notify conversion (a timeout returns, nothing is delivered later). The tool's own
   * name is unchanged; only the semantics the legacy caller was promised differ.
   */
  legacyAlias?: string;
  /** Set when the call passed a card or a grant. */
  approval?: {
    outcome: "approved" | "granted";
    approvalId?: string;
    grantId?: string;
    /** Card secret values for this write only: never logged, stored, returned. */
    secrets?: Record<string, string>;
    /** The user approved with the card's `rememberOption` (the tool keeps what it remembers). */
    remember?: true;
    /** The frozen pins (`ApprovalPreview.pins`) to re-verify before writing. */
    pins?: Record<string, string>;
  };
}

// ---------------------------------------------------------------------------
// The tool
// ---------------------------------------------------------------------------

/** MCP tool annotations: hints describing the MOST dangerous action the tool can take. */
export interface ToolAnnotations {
  readOnlyHint?: boolean;
  destructiveHint?: boolean;
  idempotentHint?: boolean;
  openWorldHint?: boolean;
}

export interface OrquesterTool<Shape extends z.ZodRawShape = z.ZodRawShape> {
  /** `^[a-z][a-z0-9_]{0,47}$`; external names win. */
  name: string;
  title: string;
  /** ≤ 1 000 bytes (`html_render` / `html_preview` ≤ 2 000). */
  description: string;
  /** Appended for chat callers only. */
  chatNote?: string;
  /** Appended for external callers only. */
  externalNote?: string;
  input: Shape;
  /** Keys stripped from the external schema (an external call naming one is `INVALID_ARGUMENT`). */
  chatOnlyInput?: readonly (keyof Shape)[];
  /** Keys stripped from the chat schema. */
  externalOnlyInput?: readonly (keyof Shape)[];
  audiences: readonly Audience[];
  /** The group it is filed under (`TOOLSETS`; external `_meta["orquester/toolset"]`). Never a switch: every chat tool is on in every chat. */
  toolset: ToolsetId;
  /**
   * The chat tier, fixed or per call: from the arguments (e.g. `dryRun` → read) and the resolved
   * scope claim (`ScopeClaim.resolved`, what `scope` looked up). Called by the executor AFTER `scope`,
   * once per call; the gate, the card, grant options and the turn policy all use that one value.
   * Advertised as its widest (`admin`) wherever no call is at hand (external `_meta`, TOOLSETS badges).
   */
  tier: Tier | ((args: z.infer<z.ZodObject<Shape>>, scope: ScopeClaim) => Tier);
  /** Required when the tier can be `admin`; per call like `tier`. */
  adminFamily?: AdminFamily | ((args: z.infer<z.ZodObject<Shape>>, scope: ScopeClaim) => AdminFamily);
  /** Allowed while the caller plans even though it changes something (`html_render`, `request_secret`, …). */
  planSafe?: boolean;
  /**
   * boxes: every call spends the owner's money (`create_box`): a
   * `spend` card of this family in EVERY permission mode — workflow-owned and agent-to-agent chats
   * included (nobody may be watching: the card waits, a push goes out, and it expires as
   * `APPROVAL_TIMEOUT`) — never covered or offered a grant, refused while planning. Requires `approval`.
   * Per call (devices: `open_device` spends only when it must rent a host the owner did not
   * pre-approve, which its `scope` looks up into `ScopeClaim.resolved.spendFamily`): undefined = no
   * spend card for this call.
   */
  spendFamily?: SpendFamily | ((args: z.infer<z.ZodObject<Shape>>, scope: ScopeClaim) => SpendFamily | undefined);
  scope(args: z.infer<z.ZodObject<Shape>>, ctx: ScopeContext): Promise<ScopeClaim>;
  /** The card's content; required when the tier can be `admin`, and with `spendFamily`. */
  approval?(args: z.infer<z.ZodObject<Shape>>, ctx: ScopeContext): Promise<ApprovalPreview>;
  annotations: ToolAnnotations;
  /** Result keys whose string values are secrets handed to the agent (masked by the host afterwards). */
  secretResultKeys?: readonly string[];
  /**
   * Chat: never deferred behind a harness's tool search (Claude Code's `_meta`
   * `anthropic/alwaysLoad`): the full entry is in every request, not just its name. Only for a tool
   * agents miss when they see the name alone, and that the tool-use eval shows they then use.
   */
  alwaysLoad?: boolean;
  /** Called ONLY by the executor, with the frozen arguments. */
  run(args: z.infer<z.ZodObject<Shape>>, ctx: CallContext): Promise<Record<string, unknown> | CallToolResult>;
}

/** Any tool, whatever its shape (each one is checked by {@link defineTool}). */
export type AnyOrquesterTool = OrquesterTool<any>;

/** Identity helper that infers a tool's argument type from its shape. */
export function defineTool<Shape extends z.ZodRawShape>(tool: OrquesterTool<Shape>): OrquesterTool<Shape> {
  return tool;
}

// ---------------------------------------------------------------------------
// What an audience is served
// ---------------------------------------------------------------------------

/** The keys an audience never sees: the other audience's only-inputs. */
function strippedKeys(tool: AnyOrquesterTool, audience: Audience): readonly string[] {
  return ((audience === "external" ? tool.chatOnlyInput : tool.externalOnlyInput) ?? []) as readonly string[];
}

/** The tool's input shape as `audience` is served it. */
export function audienceShape(tool: AnyOrquesterTool, audience: Audience): z.ZodRawShape {
  const stripped = new Set(strippedKeys(tool, audience));
  return Object.fromEntries(Object.entries(tool.input as z.ZodRawShape).filter(([key]) => !stripped.has(key)));
}

/** The description one audience reads: the shared text plus that audience's note. */
export function audienceDescription(tool: AnyOrquesterTool, audience: Audience): string {
  const note = audience === "external" ? tool.externalNote : tool.chatNote;
  return note ? `${tool.description} ${note}` : tool.description;
}

// ---------------------------------------------------------------------------
// Annotation presets (as the external server has spelled them)
// ---------------------------------------------------------------------------

/**
 * `openWorldHint: false` says a tool touches only the daemon's own state. A read qualifies; a tool
 * that drives an agent does not — the agent it drives can reach anything — so it keeps the default.
 */
export const READ_ONLY: ToolAnnotations = { readOnlyHint: true, idempotentHint: true, openWorldHint: false };
export const MUTATING: ToolAnnotations = { readOnlyHint: false, destructiveHint: false, idempotentHint: false };
export const MUTATING_IDEMPOTENT: ToolAnnotations = { readOnlyHint: false, destructiveHint: false, idempotentHint: true };
export const DESTRUCTIVE: ToolAnnotations = { readOnlyHint: false, destructiveHint: true, idempotentHint: true };
/** A write that stays inside the daemon's own state: the same hints, and no open world. */
export const closedWorld = (annotations: ToolAnnotations): ToolAnnotations => ({ ...annotations, openWorldHint: false });
