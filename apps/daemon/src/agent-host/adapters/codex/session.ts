/**
 * Codex adapter — one `codex app-server` child per thread (spec §3.1, §3.2,
 * §4.1, §4.5 Codex).
 *
 * Ported from T3 Code (MIT):
 * `apps/server/src/provider/Layers/CodexSessionRuntime.ts`, reimplemented in
 * plain TypeScript without Effect and with the deadlines T3 lacks (§3.1: T3's
 * `initialize` is an unbounded await, which turns a provider that starts but
 * never answers into a permanently `starting` thread).
 *
 * The invariants this file exists to hold:
 *
 * - **A running state never outlives its process.** `handleExit` settles the
 *   in-flight turn, closes every live task `stopped`, fails every parked
 *   request and only then emits `session.exited` (§3.1).
 * - **Settle before interrupt.** Every pending approval and user-input request
 *   is cancelled and emitted as resolved BEFORE `turn/interrupt` reaches the
 *   provider. On this CLI the interrupt itself needs no settling — but it
 *   abandons open requests and `inProgress` items: no `item/completed` ever
 *   comes for them, and no `serverRequest/resolved` before the turn's end
 *   (fixtures README observation 5; whether the one that follows the end is
 *   the server's own resolution is read, not captured — observation 20).
 *   Settling first answers each request while the server still holds it, in
 *   either reading.
 * - **Interrupt is turn-scoped**, enforced client-side: a stale turn id is a
 *   hard `-32600 "no active turn to interrupt"` on the wire, not a no-op.
 * - **A card nobody answered ends with the wait on it.** The end of the turn
 *   that raised it (this thread's own or a collab child's), its thread's
 *   close, or a `serverRequest/resolved` naming it settles it as a Stop would
 *   — once, on the stamps it was opened with — and answers nothing on the
 *   wire, which is safe whether or not the server still holds the request
 *   (`withdrawRequests`; fixtures README observation 20).
 * - **Plan mode is sticky**, so `collaborationMode` is sent on every turn
 *   including `{mode:"default"}` (fixtures README observation 9).
 * - **Every interrupt through the adapter pauses an active goal first**
 *   (goals §6.2.4): `turn/interrupt` alone leaves the goal active and Codex
 *   starts its next continuation turn at once. That is the user's Stop AND
 *   the host's turn watchdog, whose stall interrupt goes through the same
 *   `interruptTurn` — one owner for a goal's turns, so a goal whose turn
 *   stalls is interrupted and paused, never interrupted and continued. A
 *   session stop (a deploy's drain-restart) never pauses: Codex continues the
 *   goal on resume.
 * - **An active goal's turns belong to the host's watchdog**: this session's
 *   own liveness watchdog stands down while the tracked goal is active, and
 *   takes the turn back when it no longer is.
 */

import {
  MCP_APP_EXTENSION_ID,
  MCP_APP_MIME_TYPE,
  MCP_APP_RESOURCE_SCHEME,
  normalizeMcpAppToolResult,
  type McpAppCallToolResult,
  type McpAppReference
} from "@orquester/api/agent-chat";
import type {
  AgentGoal,
  ApprovalDecision,
  ApprovalOption,
  AttachmentRef,
  GoalUpdatedPayload,
  InteractionMode,
  ModelSelection,
  ProviderSession,
  ProviderSessionStatus,
  RuntimeMode,
  Skill,
  ThreadSnapshot,
  UserInputQuestion
} from "@orquester/api/agent-chat";
import { SESSION_TOOLS_SERVER_NAME, isSessionToolsServerName } from "@orquester/api/agent-chat";

import type {
  AdapterContext,
  AdapterMcpTool,
  GoalCommandOptions,
  GoalCommandResult,
  HostGoalCommand,
  RollbackTarget,
  SessionCatalog
} from "../../adapter.ts";
import { isUsableConversationId } from "../../orchestration/resume.ts";
import {
  AGENT_HOST_DEADLINES,
  DeadlineExceededError,
  TURN_LIVENESS_WINDOWS,
  withDeadline
} from "../../support/deadline.ts";
import {
  describeExit,
  exitOutcome,
  spawnProviderChild,
  type ChildExitReason,
  type ProviderChild
} from "../../support/spawn.ts";
import { ProviderLeftovers } from "../../support/provider-leftovers.ts";
import { StderrCapture } from "../../support/stderr.ts";
import { appendAttachmentPathLines, planAttachments, type AttachmentPathLine } from "../attachment-lines.ts";
import { childItemId, notificationThreadId } from "./child-routing.ts";
import type {
  ClientRequestParamsByMethod,
  ClientRequestResultsByMethod,
  CodexProtocol,
  ServerNotificationMethod,
  ServerRequestMethod,
  ServerRequestResultsByMethod
} from "./_generated/index.ts";
import {
  DEFAULT_APPROVAL_OPTIONS,
  approvalOptionsFromAvailableDecisions,
  toCommandDecision,
  toElicitationAction,
  toFileChangeDecision,
  toPermissionsResponse,
  unknownAvailableDecisions
} from "./decisions.ts";
import {
  CODEX_GOAL_COMMAND_MS,
  CODEX_GOAL_SETTLE_MS,
  CodexGoalTracker,
  GOAL_AT_BUDGET_SUMMARY,
  GOAL_BUDGET_REACHED_SUMMARY,
  NO_GOAL_SUMMARY,
  NO_GOAL_TO_EDIT_SUMMARY,
  agentGoalFromCodex,
  codexGoalCarry,
  codexGoalStatusSummary
} from "./goal.ts";
import {
  interactionModeToCollaborationMode,
  normaliseSkillMentions,
  runtimeModeToThreadConfig,
  runtimeModeToTurnSandboxPolicy
} from "./modes.ts";
import {
  CODEX_RAW_REQUEST,
  CodexNormaliser,
  canonicalRequestType,
  goalUpdatedEvents,
  presentableError,
  type RuntimeEventDraft
} from "./normalise.ts";
import {
  CodexPeer,
  CodexRequestRefusal,
  CodexRequestWithdrawn,
  CodexRpcError,
  describeError,
  isNoActiveTurnError,
  type CodexServerRequest
} from "./protocol.ts";
import { CodexUsageTracker } from "./usage.ts";
import { codexProfileSkillDisables, codexProfileSkillsConfig, type CodexProfileLaunch } from "./profile.ts";
import { CODEX_SLASH_COMMANDS, skillsFromList } from "./probe.ts";
import {
  codexBoxMcpOverrides,
  codexDenyConfig,
  codexSessionToolsConfig,
  codexSessionToolsServerName,
  codexSessionToolsContext,
  codexTurnHintContext,
  type CodexConfigValue,
  type CodexSessionToolsLaunch
} from "./session-tools.ts";
// boxes:
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { parse as parseToml } from "@decimalturn/toml-patch";
import type { BoxLaunch } from "../../boxes/index.ts";
import { tomlMcpSpec } from "../../boxes/mcp-plan.ts";
import {
  MCP_APP_READ_CACHE_MS,
  MCP_APP_TOOLS_CACHE_MS,
  captureMcpApp,
  mcpAppReferenceForCall,
  McpAppFrameHold,
  McpAppSessionCache,
  type McpAppSnapshotStore
} from "../mcp-app-capture.ts";
import {
  IMAGE_NOT_SAVED,
  NO_IMAGE,
  hasImageSource,
  storeCodexImage,
  withImageOutcome,
  type CodexImageGenerationItem,
  type CodexImageOutcome
} from "./image-generation.ts";

/**
 * What a resumed session persists. Codex's cursor is just `{threadId}` (§4.1),
 * which means the **minimal create-time cursor the host builds from the resume
 * picker is identical to the full one** — `resumeCursorFor("codex", …)` in
 * `orchestration/resume.ts` returns exactly this shape, so §6.1 resume needs no
 * widening here, only the guarantee (and the test) that it round-trips.
 */
interface CodexResumeCursor {
  threadId: string;
}

/**
 * A cursor that fails its own shape check means "no resume", **never** an
 * error (§4.1).
 *
 * The id is shape-checked with the host's own rule rather than a local one, so
 * a cursor the host would have refused to build cannot sneak in through
 * `meta.json` written by an older bundle. It is not a security boundary — the
 * id rides `thread/resume {threadId}` as a JSON string, never argv — but a
 * `..`-shaped or flag-shaped id is a corrupt cursor, and §4.1 says a corrupt
 * cursor means no resume.
 */
function parseResumeCursor(value: unknown): CodexResumeCursor | null {
  if (typeof value !== "object" || value === null) {
    return null;
  }
  const threadId = (value as { threadId?: unknown }).threadId;
  return isUsableConversationId(threadId) ? { threadId } : null;
}

/** The credential fields of Codex's login frames (`account/login/start` params, the refresh answer). */
const CODEX_AUTH_FRAME_FIELDS = ["accessToken", "apiKey", "idToken", "refreshToken"] as const;

/**
 * A frame as the raw log may keep it: the credentials of `account/login/start`'s params and of
 * the answer to `account/chatgptAuthTokens/refresh` (a `{id, result}` with no method) replaced
 * BEFORE the frame leaves the session, so no later stage can write them out — the raw log's own
 * scrub (`store/raw-log.ts`) is the second line, not the only one. Anything else passes as is.
 */
function redactCodexAuthFrame(frame: unknown): unknown {
  if (typeof frame !== "object" || frame === null) return frame;
  const record = frame as Record<string, unknown>;
  let out: Record<string, unknown> | null = null;
  for (const section of ["params", "result"] as const) {
    const value = record[section];
    if (typeof value !== "object" || value === null || Array.isArray(value)) continue;
    const fields = value as Record<string, unknown>;
    if (!CODEX_AUTH_FRAME_FIELDS.some((field) => typeof fields[field] === "string")) continue;
    const scrubbed = { ...fields };
    for (const field of CODEX_AUTH_FRAME_FIELDS) {
      if (typeof scrubbed[field] === "string") scrubbed[field] = "[redacted]";
    }
    out = { ...(out ?? record), [section]: scrubbed };
  }
  return out ?? frame;
}

export interface CodexSessionOptions {
  context: AdapterContext;
  threadId: string;
  cwd: string;
  /** Absolute, already expanded — nothing shell-expands an env value (§3.1). */
  codexHome?: string;
  bin: string;
  env: Record<string, string>;
  runtimeMode: RuntimeMode;
  modelSelection: ModelSelection;
  /** The context the user gave the chat's model (`context-windows.ts`), as thread config keys. */
  autoCompact?: { model_context_window: number; model_auto_compact_token_limit: number };
  resumeCursor?: unknown;
  requireResume?: boolean;
  /**
   * The fold's goal for this thread (goals §4.6 `knownGoal`), so only a real
   * change becomes a `thread.goal.updated` — a resume that finds the goal the
   * thread already shows is no news.
   */
  knownGoal?: AgentGoal | null;
  /**
   * This start restarts the session for an account switch (goals §4.6
   * `carryGoal`). A goal lives in `goals_1.sqlite` under the thread's
   * `CODEX_HOME`, which managed homes do not share, so the new home may not
   * know it: it is re-created rather than reported cleared (goals §6.2.2).
   */
  carryGoal?: boolean;
  emit: (draft: RuntimeEventDraft) => void;
  /** Called once the session has settled for good, so the adapter can forget it. */
  onClosed: () => void;
  /**
   * The thread's `orquester` session-tool server (design 2026-10-14 §1.2) —
   * present only when a toolkit is registered. Its credential is already in
   * `env`; `revoke` is called once the child is gone.
   */
  sessionTools?: CodexSessionToolsLaunch & { revoke(): void };
  /**
   * MCP servers to switch off when the thread has NO session-tool grant (its denials never fail
   * open, unified MCP §12.1); with a grant they ride `sessionTools.deny`.
   */
  deniedMcpServers?: readonly string[];
  /**
   * What the thread's MCP Apps told the agent (`ui/update-model-context`,
   * spec 2026-10-14 §3), keyed by app, read at every `turn/start`: each rides
   * as UNTRUSTED `additionalContext` — text an MCP server wrote, which Codex
   * renders as quoted user-side input, never as instructions — and Codex
   * resends an entry only when it changed.
   */
  appContext?: () => ReadonlyMap<string, string>;
  /** The adapter's stored MCP App snapshots, so an unchanged document is stored once per thread. */
  mcpAppSnapshots?: McpAppSnapshotStore;
  /**
   * An Agent Profile thread (spec 2026-10-18 §6.2, `profile.ts`): `codexHome` is its prepared
   * home. The child MUST report that home on `initialize` (else the start fails — never a Global
   * launch), and every `thread/start`/`thread/resume` switches off the skills that are not the
   * profile's, from a fresh `skills/list`.
   */
  profile?: CodexProfileLaunch;
  /**
   * boxes (spec 2026-10-19 §7, §8.4, §8.5): `codex app-server` runs in this box. `cwd`,
   * `codexHome` and `bin` above are then the BOX's; `env` is the box env. The session logs in
   * with `chatgptAuthTokens` (a brokered access token, never a refresh token), answers
   * `account/chatgptAuthTokens/refresh` through the broker, and moves the thread's own MCP
   * servers to the host behind `orq-agent mcp-bridge`.
   */
  box?: CodexBoxLaunch;
}

/** A box start's pieces (`index.ts` builds them). */
export interface CodexBoxLaunch {
  launch: BoxLaunch;
  /** Removed from `orq-agent`'s own environment. */
  envUnset: readonly string[];
  /**
   * HOST path of the CODEX_HOME the box's is a synced copy of (the account home, or a profile's
   * prepared home): its `config.toml` holds the MCP server definitions with their secrets, which
   * the box's copy has blanked.
   */
  hostCodexHome?: string;
}

/** What every parked server→client request carries, approval or question. */
interface ParkedRequest {
  requestId: string;
  /** The server's own JSON-RPC id — what `serverRequest/resolved` names. */
  providerRequestId: string;
  /** The collab child whose card this is; absent for this thread's own. */
  childThreadId?: string;
  /**
   * The provider turn that raised it — the request's own `turnId` (a child's
   * own turn, for a child's card); absent for a card asked outside any turn
   * (an MCP elicitation may be), which no turn's end ends.
   */
  providerTurnId?: string;
  /**
   * Settle it with nobody's answer, once the wait on it has ended: its
   * cancelled row, and the handler ends writing nothing
   * ({@link CodexRequestWithdrawn}).
   */
  withdraw: (reason: string) => void;
  /**
   * The session's own teardown cancels it (an interrupt, a Stop): its
   * cancelled row — `withdrawn`, nobody answered — and the handler answers the
   * server's request as a cancel (`cancel`, or no answers), which a transport
   * that answers inline needs before the interrupt reaches it (§4.1). Never
   * `settle`, which carries the user's own answers — a `cancel` among them.
   */
  cancel: () => void;
  /**
   * The transport is gone: its cancelled row (`withdrawn`), and the handler
   * fails — nothing can be written back.
   */
  fail: (error: Error) => void;
}

interface PendingApproval extends ParkedRequest {
  method: string;
  settle: (decision: ApprovalDecision) => void;
}

interface PendingUserInput extends ParkedRequest {
  settle: (answers: Record<string, unknown>) => void;
}

/** Live tasks, so a dead child can close every one with `status:"stopped"` (§3.1). */
interface LiveTask {
  taskId: string;
  agentId?: string;
  agentPath?: string;
}

/**
 * The request bookkeeping of one thread's items: the ones the user was asked
 * about, and the file changes whose card joins their diff — this thread's own
 * (`askedItemIds`, `fileChangesByItem`) or a collab child's, under its
 * namespaced item ids ({@link CodexSession.childRequests}).
 */
interface RequestBookkeeping {
  asked: Set<string>;
  fileChanges: Map<string, CodexProtocol.v2.FileUpdateChange[]>;
}

export class CodexSession {
  readonly threadId: string;

  private readonly options: CodexSessionOptions;
  private readonly usage = new CodexUsageTracker();
  /**
   * The thread's goal as this session knows it (goals §6): seeded from the
   * fold, fed by the normaliser's goal arms and by the replies to this
   * session's own goal requests, and read by Stop.
   */
  private readonly goals: CodexGoalTracker;
  /** `/goal` commands waiting for {@link CodexGoalTracker.settled} (fix round 1). */
  private readonly goalSettleWaiters = new Set<() => void>();
  private readonly normaliser: CodexNormaliser;
  /** The name our server has in this thread once `start` read the config; "" without a grant. */
  private sessionToolsServerName: string | undefined;
  /** The MCP servers this thread's effective config defines (`config/read`); undefined when unread. */
  private effectiveMcpServers: ReadonlySet<string> | undefined;
  /** boxes: the overrides that bridge this box thread's own MCP servers to the host. */
  private boxMcpOverrides: Map<string, CodexConfigValue> | undefined;
  /** A profile thread's skill switch-offs (`profile.ts`), read by `start` before the thread opens. */
  private profileSkillsConfig: NonNullable<CodexProtocol.v2.ThreadStartParams["config"]> = {};
  /** A profile thread's skills as its last start listed them, minus the switched-off ones. */
  private profileSkills: Skill[] | undefined;
  /**
   * §3.1 requires the excerpt to be redacted before it leaves the host — home
   * paths collapsed to `~` as well as token masking. `redactStderr` only
   * collapses the dirs it is handed, so the account home and the daemon HOME
   * are both passed or every Codex warning leaks
   * `/var/lib/orquester/daemon/agent-accounts/codex/<accountId>/home/...`
   * (which also discloses the account id) into `events.ndjson` (S1 finding 4).
   */
  private readonly stderr: StderrCapture;
  private readonly pendingApprovals = new Map<string, PendingApproval>();
  private readonly pendingUserInputs = new Map<string, PendingUserInput>();
  private readonly liveTasks = new Map<string, LiveTask>();
  /**
   * Item ids the user was actually asked about. An item that completes
   * `declined` WITHOUT one of these was refused by the CLI's own policy, not
   * by the user, and §4.2 wants that as `tool.denied`. This thread's own
   * items; a collab child's are in {@link childRequests}.
   */
  private readonly askedItemIds = new Set<string>();
  /**
   * `fileChange` item id → the changes it declared.
   *
   * `item/fileChange/requestApproval` is a MUCH thinner shape than the command
   * one: it carries no `availableDecisions`, no path and **no diff at all**.
   * The diff lives on the `item/started` `fileChange` item that precedes it,
   * so "an approval card must be rendered by joining on `itemId`, not from the
   * request alone" (fixtures README obs. 2). The card cannot do that join —
   * it never sees the item payload — so the adapter does it here (E2E E7).
   * This thread's own items; a collab child's are in {@link childRequests}.
   */
  private readonly fileChangesByItem = new Map<string, CodexProtocol.v2.FileUpdateChange[]>();
  /**
   * The same two bookkeeping sets for each collab child, by child thread id,
   * under the child's namespaced item ids (`childItemId`, as its rows carry
   * them). Kept apart because a child works on past the parent's turn: its
   * card can stay open while the parent's `wait` returns and the parent's turn
   * settles, and clearing its entries there read the user's decline as "you
   * were not asked" and lost its diff. They end with the child's own
   * `turn/completed` or `thread/closed` — as its still-open cards do
   * ({@link withdrawRequests}) — a Stop, or the exit.
   */
  private readonly childRequests = new Map<string, RequestBookkeeping>();

  private child: ProviderChild | null = null;
  /** This launch's leftover sweep (local launches only). */
  private leftovers: ProviderLeftovers | null = null;
  private peer: CodexPeer | null = null;
  private providerThreadId: string | null = null;
  private historyMode: CodexProtocol.v2.ThreadHistoryMode = "paginated";
  private announcedThreadId: string | null = null;
  private status: ProviderSessionStatus = "starting";
  private lastError: string | undefined;
  private activeTurnId: string | null = null;
  private modelSelection: ModelSelection;
  private runtimeMode: RuntimeMode;
  private hostInitiatedClose = false;
  private exitHandled = false;
  private closedPromise: Promise<void> | null = null;
  private requestSeq = 0;
  /**
   * boxes: the access token the box's app-server holds — the login's, then each refresh answer's.
   * A refresh request means the provider refused it, so it goes to the broker as
   * `rejectedAccessToken` (renewed rather than handed out again).
   */
  private boxAccessToken: string | null = null;
  /**
   * Unique per PROVIDER SESSION (E2E round 2, R2-1).
   *
   * A request id must be unique for the lifetime of the THREAD, not of the
   * connection: a thread outlives its provider sessions (a host restart, then
   * `thread/resume`), while the counter restarts at 1 with every new session.
   * Without this epoch the first approval of session two is spelled exactly
   * like the first approval of session one — which the host has already
   * resolved and tombstoned — so the new card was swallowed and the turn hung
   * on a prompt the user never saw.
   */
  private readonly requestEpoch: string;
  private livenessTimer: NodeJS.Timeout | null = null;
  private lastActivityAt = Date.now();
  /**
   * True once any MCP server has reported startup on this connection — the
   * cheap live signal that MCP is configured at all, which gates the
   * before-turn `config/mcpServer/reload` (§4.5 "Turn"; R3 finding 10).
   */
  private sawMcpServer = false;
  /**
   * MCP Apps (spec 2026-10-14 §3): while an app's resource is read for a
   * completed call, every later frame waits here, so the call's row — with
   * its app — keeps its place ahead of the reply and the turn's end.
   */
  private readonly frames: McpAppFrameHold;
  /** An app's snapshot by server + URI, reused for a while without pausing the stream again. */
  private readonly appReads = new McpAppSessionCache<McpAppReference>(MCP_APP_READ_CACHE_MS);
  /** A server's tools for an app's requests; dropped when an MCP server restarts. */
  private readonly appTools = new McpAppSessionCache<AdapterMcpTool[]>(MCP_APP_TOOLS_CACHE_MS);
  /**
   * Codex's own images (design 2026-11-10 §9.4) this session already stored,
   * by provider thread + item: a completion seen again reuses the outcome
   * rather than storing the picture twice.
   */
  private readonly storedImages = new Map<string, CodexImageOutcome>();
  private readonly createdAt: string;
  private updatedAt: string;

  constructor(options: CodexSessionOptions) {
    this.options = options;
    this.threadId = options.threadId;
    this.frames = new McpAppFrameHold((error) => {
      options.context.logger.error("codex: a held frame failed", {
        threadId: options.threadId,
        error: describeError(error)
      });
    });
    this.modelSelection = options.modelSelection;
    this.runtimeMode = options.runtimeMode;
    // Through the `IdGen` seam, so a captured event log stays byte-stable.
    this.requestEpoch = options.context.ids.uuid();
    this.goals = new CodexGoalTracker({
      known: options.knownGoal ?? null,
      carry: options.carryGoal === true,
      // The progress throttle runs on the host's clock seam, like every stamp.
      now: () => options.context.clock.now().getTime()
    });
    this.normaliser = new CodexNormaliser({
      usage: this.usage,
      ownThreadId: () => this.providerThreadId,
      goals: this.goals
    });
    this.stderr = new StderrCapture({
      homeDirs: [options.codexHome, options.env.HOME].filter(
        (dir): dir is string => typeof dir === "string" && dir.length > 0
      )
    });
    this.createdAt = options.context.clock.nowIso();
    this.updatedAt = this.createdAt;
  }

  // -------------------------------------------------------------------------
  // Public surface
  // -------------------------------------------------------------------------

  summary(): ProviderSession {
    return {
      threadId: this.threadId,
      status: this.status,
      runtimeMode: this.runtimeMode,
      cwd: this.options.cwd,
      model: this.modelSelection.model,
      ...(this.providerThreadId !== null
        ? { resumeCursor: { threadId: this.providerThreadId } satisfies CodexResumeCursor }
        : {}),
      ...(this.activeTurnId !== null ? { activeTurnId: this.activeTurnId } : {}),
      createdAt: this.createdAt,
      updatedAt: this.updatedAt,
      ...(this.lastError !== undefined ? { lastError: this.lastError } : {})
    };
  }

  get isLive(): boolean {
    return this.status !== "stopped" && this.status !== "error";
  }

  /**
   * Spawn the child, handshake, then `thread/resume` or `thread/start`.
   *
   * Every wait here is bounded and an expired deadline KILLS the child rather
   * than leaving the thread `starting` forever (§3.1).
   */
  async start(): Promise<ProviderSession> {
    // Exactly `app-server`. The registry row's `--yolo` is the terminal
    // CLI's flag (`app-server` does not take it); the runtime mode rides the
    // protocol instead — `approvalPolicy`, `approvalsReviewer` and the
    // sandbox go on `thread/start`, on `thread/resume` and on every
    // `turn/start` (§4.4).
    const box = this.options.box;
    const child: ProviderChild =
      box !== undefined
        ? // boxes: in the box, detached, so a dropped link reattaches rather than ending the thread.
          box.launch.spawn({
            command: this.options.bin,
            args: ["app-server"],
            env: this.options.env,
            envUnset: box.envUnset,
            cwd: this.options.cwd,
            detached: true
          })
        : spawnProviderChild({
            command: this.options.bin,
            args: ["app-server"],
            env: this.options.env,
            cwd: this.options.cwd
          });
    this.child = child;
    // What the app-server leaves in its own group is stopped whenever it ends — its own exit
    // included, not only a stop's group kill (`support/provider-leftovers.ts`). Not in a box.
    if (box === undefined) {
      this.leftovers = new ProviderLeftovers({ env: this.options.env, label: "codex", logger: this.options.context.logger });
      void this.leftovers.watchGroup(child.pid);
    }
    this.watchStderr(child);
    // `exited` never rejects, but `handleExit` runs the whole settle path
    // (emits, `stderr.excerpt()`, `usage.completeTurn`, `onClosed`); a throw in
    // there would be an unhandled rejection that ends the HOST, not just this
    // session (Q1 finding 34).
    void child.exited
      .then((reason) => {
        this.handleExit(reason);
      })
      .catch((error: unknown) => {
        this.options.context.logger.error("codex: exit handling failed", {
          threadId: this.threadId,
          error: describeError(error)
        });
      });

    const peer = new CodexPeer({
      stdin: child.stdin,
      stdout: child.stdout,
      handlers: {
        // Both through the MCP App hold: a frame that arrives while an app's
        // resource is read waits for it, in order (`receiveNotification`).
        onRequest: (request) => this.frames.offerAsync(() => this.handleServerRequest(request)),
        onNotification: (method, params) => {
          this.receiveNotification(method, params);
        },
        onUnknownFrame: (frame, reason) => {
          // Surfaced, NEVER dropped by a catch-all (§10). A warning never ends
          // an active turn.
          this.emit({
            type: "runtime.warning",
            payload: { message: `codex: ${reason}`, detail: frame }
          });
        },
        onMalformedLine: (line, error) => {
          this.emit({
            type: "runtime.warning",
            payload: {
              message: `codex: unparseable line (${describeError(error)})`,
              detail: line.slice(0, 500)
            }
          });
        }
      },
      onFrame: (direction, frame) => {
        this.options.context.logRawFrame(this.threadId, { direction, frame: redactCodexAuthFrame(frame) });
      }
    });
    this.peer = peer;

    this.setStatus("starting");
    this.emit({
      type: "session.started",
      payload: {
        ...(this.options.resumeCursor !== undefined
          ? { resume: this.options.resumeCursor }
          : {})
      }
    });

    const initialize = await this.bounded(
      () =>
        peer.request("initialize", {
          clientInfo: { name: "orquester", title: "Orquester", version: HOST_CLIENT_VERSION },
          capabilities: {
            experimentalApi: true,
            requestAttestation: false,
            // MCP Apps (SEP-1724 extension negotiation, spec 2026-10-14 §3):
            // Codex's MCP client declares the UI extension to the user's
            // servers only when its own client does, so servers attach their
            // UI resources and Codex names them on the call's item.
            extensions: { [MCP_APP_EXTENSION_ID]: { mimeTypes: [MCP_APP_MIME_TYPE] } }
          }
        }),
      AGENT_HOST_DEADLINES.handshakeMs,
      "initialize"
    );
    // `initialized` takes no params; the server rejects an explicit null.
    peer.notify("initialized");
    // boxes: the box holds no `auth.json` — log the app-server in with a brokered access token.
    if (box !== undefined) await this.loginBox(box);

    const profile = this.options.profile;
    if (profile !== undefined && initialize.codexHome !== profile.codexHome && initialize.codexHome !== profile.codexHomeReal) {
      // A profile thread that is not running in its prepared home would load the account's
      // global setup: refuse it (spec §2 anti-goals) rather than warn.
      throw new Error(
        "This chat's Agent Profile could not be applied: Codex did not start in the profile's prepared home, so the agent was not started."
      );
    }
    if (
      this.options.codexHome !== undefined &&
      initialize.codexHome !== this.options.codexHome
    ) {
      // `codexHome` comes back on `initialize` in 0.154.0 — a cheap way to
      // verify a CODEX_HOME override actually landed (fixtures README obs. 18).
      this.emit({
        type: "runtime.warning",
        payload: {
          message: "codex is using a different CODEX_HOME than this account's home",
          detail: { requested: this.options.codexHome, actual: initialize.codexHome }
        }
      });
    }

    await this.resolveSessionToolsServerName();
    // boxes: the thread's own MCP servers move to the host (`codexBoxMcpOverrides`).
    if (box !== undefined) await this.resolveBoxMcpServers(box);
    if (profile !== undefined) await this.resolveProfileSkills(profile);
    await this.openThread();
    this.setStatus("ready");
    return this.summary();
  }

  /**
   * Start a turn, or STEER the one already running.
   *
   * `turn/start` on a thread with an active turn injects into it and is
   * neither an error nor a second turn (§4.1) — the reply's turn id is the
   * active one, which is why the returned id is taken from the response rather
   * than minted here.
   */
  async sendTurn(input: {
    input: string;
    attachments: readonly AttachmentRef[];
    modelSelection?: ModelSelection;
    interactionMode: InteractionMode;
    continuation?: boolean;
  }): Promise<{ turnId: string; resumeCursor: CodexResumeCursor }> {
    const peer = this.requirePeer();
    const providerThreadId = this.requireProviderThreadId();
    if (input.modelSelection !== undefined) {
      this.modelSelection = input.modelSelection;
    }

    // Images by PATH, never base64 (§4.5). Everything else is a path line the
    // agent reads itself — appended here, because the host forwards the text
    // verbatim (§4.6.9) and adds nothing of its own (`attachment-lines.ts`).
    const imageItems: CodexProtocol.v2.UserInput[] = [];
    const pathLines: AttachmentPathLine[] = [];
    for (const { attachment, native, pathLabel } of planAttachments(input.attachments, ref => ref.type === "image")) {
      const path = await this.options.context.resolveAttachmentPath(this.threadId, attachment.id);
      if (native) {
        imageItems.push({ type: "localImage", path });
      } else {
        pathLines.push({ name: pathLabel, path });
      }
    }
    // Forwarded verbatim except for the §4.6.8 skill-mention normalisation and
    // the path-line suffix. The host does not validate a `/command` against any
    // catalog, does not rewrite it and does not block it — the CLI decides
    // (§4.6.5 c).
    const text = appendAttachmentPathLines(
      input.input.length > 0 ? normaliseSkillMentions(input.input) : "",
      pathLines
    );
    const items: CodexProtocol.v2.UserInput[] = [];
    if (text.length > 0) {
      items.push({ type: "text", text, text_elements: [] });
    }
    items.push(...imageItems);

    const config = runtimeModeToThreadConfig(this.runtimeMode);
    const effort = selectedOptionOf(this.modelSelection, "effort");
    const serviceTier = selectedOptionOf(this.modelSelection, "serviceTier");
    const sessionToolsContext = codexSessionToolsContext(this.sessionToolsLaunch());
    const turnHintContext = codexTurnHintContext(this.sessionToolsLaunch(), input.input);

    const params: CodexProtocol.v2.TurnStartParams = {
      threadId: providerThreadId,
      input: items,
      approvalPolicy: config.approvalPolicy,
      // ALWAYS explicit, including on resume: omitting it keeps the thread's
      // previous reviewer and leaves `auto_review` sticky (§4.4).
      approvalsReviewer: config.approvalsReviewer,
      sandboxPolicy: runtimeModeToTurnSandboxPolicy(this.runtimeMode),
      model: this.modelSelection.model,
      ...(effort !== undefined ? { effort } : {}),
      ...(serviceTier !== undefined ? { serviceTier } : {}),
      // Sent on EVERY turn, `{mode:"default"}` included: leaving it off does
      // not return the thread to default and traps it in plan mode forever
      // (fixtures README observation 9).
      collaborationMode: interactionModeToCollaborationMode(input.interactionMode, {
        model: this.modelSelection.model,
        ...(effort !== undefined ? { effort } : {})
      }),
      // The "Orquester" instruction block (design 2026-10-14 §1.4): additive
      // application context beside the user's input, never in it.
      ...(sessionToolsContext !== undefined ? { additionalContext: sessionToolsContext } : {})
    };
    // The thread's MCP Apps' context (spec 2026-10-14 §3) rides beside the
    // instruction block, never in place of it: the apps' keys are
    // `mcp-app:<itemId>`, and the block's own key is written last regardless.
    const appContext = this.additionalAppContext();
    if (appContext !== undefined) {
      params.additionalContext = { ...appContext, ...params.additionalContext };
    }
    if (turnHintContext !== undefined) {
      params.additionalContext = { ...params.additionalContext, ...turnHintContext };
    }

    // Best-effort, before the turn (§4.5 "Turn"): an MCP server added to
    // `~/.codex/config.toml` mid-session is otherwise not picked up until the
    // thread restarts (R3 finding 10). Awaited so the reload really precedes
    // the turn, but never allowed to fail it.
    if (this.sawMcpServer) {
      try {
        await withDeadline(() => peer.request("config/mcpServer/reload", undefined), {
          label: "codex config/mcpServer/reload",
          timeoutMs: AGENT_HOST_DEADLINES.probeMs
        });
      } catch {
        // A server that cannot reload its MCP config still runs the turn.
      }
    }

    const response = await this.bounded(
      () => peer.request("turn/start", params),
      AGENT_HOST_DEADLINES.submitMs,
      "turn/start"
    );

    // Steering reuses the ACTIVE turn id (§4.1): `turn/start` on a live turn
    // injects into it and is neither an error nor a second turn, so the id is
    // read off the response rather than minted here — and the usage baseline
    // is left alone, or a steered turn would report only the delta since the
    // steer.
    const turnId = response.turn.id;
    const isSteering = turnId === this.activeTurnId;

    // The response can land AFTER the turn has already finished — a fast turn
    // completes on the notification stream while `turn/start`'s reply is still
    // in flight. Re-activating it would leave `activeTurnId` pointing at a
    // settled turn and the session stuck `running` for ever, with `interrupt`
    // unable to recover it (Q1 finding 3). A settled id is reported back to
    // the caller unchanged; it is a real turn that really ran.
    if (this.normaliser.hasSettled(turnId)) {
      return { turnId, resumeCursor: { threadId: providerThreadId } };
    }

    this.activeTurnId = turnId;
    if (!isSteering) {
      this.normaliser.noteTurnStarted(turnId, this.modelSelection.model, effort);
    }
    this.setStatus("running");
    this.noteActivity();
    return { turnId, resumeCursor: { threadId: providerThreadId } };
  }

  /**
   * Stop. Order matters and is the spec's, not the server's (§4.5): settle
   * approvals, settle user inputs, interrupt every live child, then the
   * parent's `turn/interrupt`.
   *
   * **Two shapes of Stop**, and the difference is the whole of R6's blocker:
   *
   * - *Turn-scoped* — `turnId` names a turn. A no-op when that turn is no
   *   longer the active one (§4.1), so a Stop racing a settling turn cannot
   *   kill the next one.
   * - *Session-scoped* — no `turnId`, which §6.2 uses for "stop the background
   *   work". Background work **outlives the turn that launched it** (§3.1), so
   *   an early return when no turn is active left subagent fleets and watch
   *   loops running with nothing to close them — and the UI's Stop sat on
   *   "Stopping…" for ever because the liveness registry never cleared.
   *
   * `pauseGoal` is set by the adapter's `interruptTurn`, which both the
   * user's Stop and the host's turn watchdog go through: an active goal is
   * paused before anything else (goals §6.2.4), so a goal whose turn stalls is
   * interrupted AND paused. Before the settle too — a `cancel` ends the turn
   * by itself (fixtures README obs. 3), and an active goal's next continuation
   * starts the moment it does. {@link stop} passes nothing: a deploy's
   * drain-restart must let Codex continue the goal on resume. This session's
   * own liveness watchdog passes nothing either, and never fires while the
   * goal is active ({@link goalOwnsLiveness}).
   */
  async interruptTurn(turnId?: string, options: { pauseGoal?: boolean } = {}): Promise<void> {
    const active = this.activeTurnId;
    if (turnId !== undefined && turnId !== active) {
      // Turn-scoped and stale. Enforced HERE because the server answers a
      // stale turn id with a hard `-32600 "no active turn to interrupt"`
      // (fixtures README observation 5).
      return;
    }

    if (options.pauseGoal === true) {
      await this.pauseGoalBeforeInterrupt();
    }

    this.settlePendingRequests();

    const peer = this.peer;
    if (peer === null || peer.isClosed) {
      // The transport is gone, so nothing can be interrupted on the wire — but
      // the live-work bookkeeping must still be closed out or it never clears.
      this.stopBackgroundWork();
      return;
    }

    if (active === null) {
      // Session-scoped Stop with no running turn: the background work IS the
      // thing being stopped (§6.2, R6 blocker).
      await this.interruptChildren(peer);
      this.stopBackgroundWork();
      return;
    }
    // The settle above only RESOLVES the handlers; their replies are written on
    // the following microtask. Without this the interrupt would reach the wire
    // first and the server would abandon the requests unanswered — which is
    // exactly the leak §4.1's ordering exists to prevent.
    await peer.whenServerRequestsSettled();

    // Step (3): every live CHILD turn first. Collab children are full threads,
    // so interrupting only the parent leaves the fleet running and spending
    // tokens (§4.5 "Interrupt, in order"; R3 finding 4).
    await this.interruptChildren(peer);

    try {
      await this.bounded(
        () =>
          peer.request("turn/interrupt", {
            threadId: this.requireProviderThreadId(),
            turnId: active
          }),
        AGENT_HOST_DEADLINES.cancelMs,
        "turn/interrupt"
      );
    } catch (error) {
      // ONLY "no active turn to interrupt" is benign — the turn settled
      // underneath us, so the user's Stop achieved what they asked for. Clear
      // the stale id so the session does not stay `running` for ever (Q1
      // finding 3).
      //
      // Every other rejection is rethrown for the host to append as
      // `provider.turn.interrupt.failed`. Swallowing the whole `CodexRpcError`
      // class (as this did) reports a real failure as a successful Stop and
      // marks the turn settled while the model keeps running and spending —
      // and `-32600` is this server's catch-all, so a malformed
      // `turn/interrupt` of OURS arrives under the very same code
      // (`13-error-envelopes.ndjson` case (c)).
      if (isNoActiveTurnError(error)) {
        if (this.activeTurnId === active) {
          this.activeTurnId = null;
          this.normaliser.noteTurnSettled();
          this.disarmLivenessWatchdog();
          this.setStatus("ready");
        }
        return;
      }
      throw error;
    }
  }

  /**
   * Close every live task with `task.completed {status:"stopped"}` (R6).
   *
   * This is what §3.1's background-liveness registry folds to drop the thread
   * out of `backgroundLiveness`, and what the roster folds to `interrupted`.
   * Without it a session-scoped Stop interrupts the fleet on the wire but
   * leaves the host still believing work is live, so the tab keeps reading
   * "working" and the UI's Stop never resolves.
   *
   * Idempotent: the registry is emptied, so a second Stop emits nothing.
   */
  private stopBackgroundWork(): void {
    // Close any tool row the abandoned work left spinning FIRST — calls before
    // tasks, as the exit and the host's leftover closers order them: a call
    // never outlives the agent that ran it.
    for (const draft of this.normaliser.closeOpenItems("failed")) {
      this.emit(draft);
    }
    for (const task of this.liveTasks.values()) {
      this.emit({
        type: "task.completed",
        payload: {
          taskId: task.taskId,
          status: "stopped",
          ...(task.agentId !== undefined ? { agentId: task.agentId } : {}),
          ...(task.agentPath !== undefined ? { agentPath: task.agentPath } : {})
        },
        ...(task.agentId !== undefined ? { agentId: task.agentId } : {})
      });
    }
    this.liveTasks.clear();
    // Then forget the agent bookkeeping so `hasSubagents` and `childTurns` do
    // not outlive the work, and the children's request bookkeeping with it.
    this.normaliser.forgetAgents();
    this.childRequests.clear();
  }

  /**
   * Interrupt every live collab child, bounded exactly as §4.5 states: 3 s per
   * child, 10 s overall, concurrency 8. A child that answers
   * `-32600 "no active turn to interrupt"` has already finished — swallowed.
   */
  private async interruptChildren(peer: CodexPeer): Promise<void> {
    const children = this.normaliser.liveChildTurns();
    if (children.length === 0) {
      return;
    }
    const queue = [...children];
    const worker = async (): Promise<void> => {
      for (;;) {
        const next = queue.shift();
        if (next === undefined) {
          return;
        }
        const [childThreadId, childTurnId] = next;
        try {
          await withDeadline(
            () => peer.request("turn/interrupt", { threadId: childThreadId, turnId: childTurnId }),
            {
              label: `codex child turn/interrupt ${childThreadId}`,
              timeoutMs: AGENT_HOST_DEADLINES.interruptChildMs
            }
          );
        } catch {
          // A wedged or already-finished child must never stop the parent's
          // interrupt — the runaway-fleet case is exactly when Stop has to work.
        }
      }
    };
    const workers = Array.from({ length: Math.min(8, queue.length) }, () => worker());
    try {
      await withDeadline(Promise.all(workers).then(() => undefined), {
        label: "codex child interrupts",
        timeoutMs: AGENT_HOST_DEADLINES.interruptAllMs
      });
    } catch {
      // The overall bound expired; the parent's interrupt still goes out.
    }
  }

  /** Answer one parked approval. Unknown ids are ignored, never thrown. */
  respondToApproval(requestId: string, decision: ApprovalDecision): void {
    const pending = this.pendingApprovals.get(requestId);
    if (pending === undefined) {
      return;
    }
    this.pendingApprovals.delete(requestId);
    // The window is "paused entirely while a request is pending" (§3.1), and a
    // pause has to move the clock: without this, answering a card that was open
    // longer than the window leaves `remaining` at its 50 ms floor and the
    // watchdog kills the turn the user just approved (Q1 finding 16).
    this.noteActivity();
    this.disarmIfIdle();
    pending.settle(decision);
  }

  respondToUserInput(requestId: string, answers: Record<string, unknown>): void {
    const pending = this.pendingUserInputs.get(requestId);
    if (pending === undefined) {
      return;
    }
    this.pendingUserInputs.delete(requestId);
    // Same pause rule as `respondToApproval` (Q1 finding 16).
    this.noteActivity();
    this.disarmIfIdle();
    pending.settle(answers);
  }

  /**
   * Native compaction (§4.1 `compaction: {type:"native"}`).
   *
   * The request returns `{}` immediately; completion is observed through the
   * turn lifecycle, because compaction runs as a **whole extra turn** and
   * `thread/compacted` never fires (fixtures README observation 8).
   */
  async compact(): Promise<void> {
    const peer = this.requirePeer();
    await this.bounded(
      () => peer.request("thread/compact/start", { threadId: this.requireProviderThreadId() }),
      AGENT_HOST_DEADLINES.submitMs,
      "thread/compact/start"
    );
  }

  /**
   * Read the thread out of band (§4.1 `ThreadSnapshot`).
   *
   * `thread/resume` hands back `turns: []` with `excludeTurns: true`, so
   * history is hydrated through `thread/turns/list` (fixtures README obs. 17).
   */
  async readThread(): Promise<ThreadSnapshot> {
    const turns = await this.listTurns();
    return {
      threadId: this.threadId,
      // `thread/turns/list` returns newest-first; the snapshot reads oldest-first.
      turns: [...turns].reverse().map((turn) => ({ id: turn.id, items: [...turn.items] }))
    };
  }

  /**
   * Roll the conversation back (§5.5).
   *
   * Paginated threads use `thread/turns/list` → `thread/revert {beforeTurnId}`
   * (fixtures README observation 7). Legacy rollouts refuse that endpoint
   * and newer CLIs have removed `thread/rollback`, so fork them at the same id.
   * `beforeTurnId` is the first turn that goes: "excluded from the replacement
   * history, together with every later turn".
   *
   * With `target` that turn is the one the host NAMED, and `numTurns` is not
   * consulted. The fold's turn ids are Codex's own — `turn/started`'s
   * `turn.id` live, `thread/turns/list`'s on a replay — while `numTurns` is
   * counted over the fold, so a thread whose own list is longer or shorter
   * (compaction runs as a whole extra turn, observation 8; a resume replays
   * only the newest page) would take a count-based cut in the wrong place
   * without refusing. The list is paged newest-first only as far back as that
   * turn, and an id it does not hold is a refusal, never a guess. Without
   * `target` (a caller that predates it) the cut is the `numTurns`-th newest.
   *
   * Neither endpoint touches the working tree — "This only changes persisted
   * conversation history" — so §5.5's checkpoint restore stays Orquester's job.
   */
  async rollbackThread(numTurns: number, target?: RollbackTarget): Promise<ProviderSession | void> {
    const peer = this.requirePeer();
    const providerThreadId = this.requireProviderThreadId();

    const legacy = this.historyMode === "legacy";
    const turns = await this.listTurns(target ? Number.POSITIVE_INFINITY : numTurns + (legacy ? 1 : 0), {
      through: target?.firstRemovedTurnId,
      includePrevious: legacy,
      withItems: false
    });
    const index = target ? turns.findIndex((turn) => turn.id === target.firstRemovedTurnId) : numTurns - 1;
    const beforeTurnId = turns[index]?.id;
    if (beforeTurnId === undefined) {
      throw new Error(
        target
          ? "codex: the turn to rewind to is no longer in this thread"
          : `codex: cannot roll back ${numTurns} turn(s); the thread has ${turns.length}`
      );
    }
    if (legacy) {
      return this.forkLegacyThread(beforeTurnId, turns[index + 1]?.id);
    }

    await this.bounded(
      () => peer.request("thread/revert", { threadId: providerThreadId, beforeTurnId }),
      AGENT_HOST_DEADLINES.sessionOpenMs,
      "thread/revert"
    );
    // The revert is durable now. Fetching the full history here could time
    // out and report failure after Codex had already discarded the turns.
  }

  /** Verify the last retained id before moving the session off the old rollout. */
  private async forkLegacyThread(beforeTurnId: string, lastKeptId: string | undefined): Promise<ProviderSession> {
    const peer = this.requirePeer();
    const threadId = this.requireProviderThreadId();
    const config = runtimeModeToThreadConfig(this.runtimeMode);
    const { thread } = await this.bounded(
      () => peer.request("thread/fork", {
        threadId,
        beforeTurnId,
        cwd: this.options.cwd,
        ...this.sessionToolsThreadConfig(),
        approvalPolicy: config.approvalPolicy,
        approvalsReviewer: config.approvalsReviewer,
        sandbox: config.sandbox,
        model: this.modelSelection.model,
        excludeTurns: true,
        deferGoalContinuation: true
      }),
      AGENT_HOST_DEADLINES.sessionOpenMs,
      "thread/fork"
    );
    if (!isUsableConversationId(thread.id) || thread.id === threadId) {
      throw new Error("Codex did not return a new thread for this rewind.");
    }
    try {
      const [last] = await this.listTurns(1, { threadId: thread.id, withItems: false });
      if (last?.id !== lastKeptId) throw new Error("Codex did not preserve the requested rewind boundary.");
      this.providerThreadId = thread.id;
      this.historyMode = thread.historyMode;
      this.announceThread(thread.id);
      return this.summary();
    } finally {
      // Only the chosen thread should remain loaded. An unsubscribe failure
      // must not undo the switch or kill the process serving the new thread.
      const unused = this.providerThreadId === thread.id ? threadId : thread.id;
      void withDeadline(() => peer.request("thread/unsubscribe", { threadId: unused }), {
        label: "codex thread/unsubscribe",
        timeoutMs: AGENT_HOST_DEADLINES.cancelMs
      }).catch((error) => this.options.context.logger.warn("codex: could not unsubscribe after rewind", error));
    }
  }

  // -------------------------------------------------------------------------
  // Goals (goals §6.2)
  // -------------------------------------------------------------------------

  /**
   * A host-parsed `/goal …` (goals §4.6, §5.1, §6.2.3), mapped onto
   * `thread/goal/*` the way Codex's own TUI maps it. A provider refusal
   * rejects in the provider's own words.
   *
   * ONE deadline ({@link CODEX_GOAL_COMMAND_MS}) covers the whole command, so
   * a wedged goal store cannot hold the thread's effect queue — Stop, the next
   * turn — for a deadline per request. Within it the command first waits,
   * briefly, for this home's goal to settle: a resume snapshot still on its
   * way or a carry still landing (fix round 1).
   *
   * A `pause` skips that wait: pausing is idempotent, and a Stop's pause must
   * never stall behind a snapshot that may not come, past the host's own
   * `AGENT_HOST_DEADLINES.goalPauseMs`. A model picked together with the
   * command is applied before any goal request ({@link applyGoalModelSelection}).
   *
   * The goal itself moves only through `thread.goal.updated` rows; the
   * summary is text only for `status`, for a goal a command found missing (or,
   * on `resume`, out of budget) and for a `clear` that found nothing to clear.
   * A `resume` handed `onlyIfPaused` — the host's own, of a goal it held for a
   * deploy (goals §5.7) — sets the goal going only when Codex's reply to the
   * `get` says `paused`, and otherwise answers `notPaused` with no text.
   */
  async goalCommand(
    command: HostGoalCommand,
    options: GoalCommandOptions = {}
  ): Promise<GoalCommandResult> {
    const peer = this.requirePeer();
    const threadId = this.requireProviderThreadId();
    const budget = goalBudget(`codex /goal ${command.kind}`, this.goalDeadline("commandMs"));
    try {
      if (command.kind !== "pause") {
        await this.goalsSettled(Math.min(this.goalDeadline("settleMs"), budget.remaining()));
      }
      await this.applyGoalModelSelection(peer, threadId, options.modelSelection, budget);
      switch (command.kind) {
        case "status":
          return {
            summary: codexGoalStatusSummary(await this.readGoal(peer, threadId, budget))
          };
        case "set": {
          // Replacing a goal — unfinished or complete — is clear, then set, so
          // the new one starts from zero rather than inheriting the old one's
          // tokens and time (goals §3.2, the TUI's own rule).
          if ((await this.readGoal(peer, threadId, budget)) !== null) {
            await this.clearGoal(peer, threadId, budget);
          }
          await this.setGoal(
            peer,
            { threadId, objective: command.objective, status: "active" },
            budget
          );
          return { summary: "" };
        }
        case "edit":
          // `set {objective}` with no goal would CREATE one, active — not what
          // an edit asked for (fix round 1, ruling 1).
          if ((await this.readGoal(peer, threadId, budget)) === null) {
            return { summary: NO_GOAL_TO_EDIT_SUMMARY };
          }
          await this.setGoal(peer, { threadId, objective: command.objective }, budget);
          return { summary: "" };
        case "pause":
          // Decided on the tracker's latest word, not a `get`: a Stop may be
          // waiting on this. A goal at its budget stays there whatever is sent.
          if (this.goals.current?.status === "budget-limited") {
            return { summary: GOAL_AT_BUDGET_SUMMARY };
          }
          // Sent without a `get` — idempotent. A goal that is not there is
          // Codex's refusal, answered like the rest.
          return (await this.setGoalUnlessMissing(peer, { threadId, status: "paused" }, budget))
            ? { summary: "" }
            : { summary: NO_GOAL_SUMMARY };
        case "resume": {
          const { goal, replied } = await this.readGoalReply(peer, threadId, budget);
          if (options.onlyIfPaused === true) {
            // Goals §5.7, the host's own resume of a goal it held: decided on
            // what Codex REPLIED, not on the tracker — a notification queued
            // before the hold's pause (a progress flush still saying `active`)
            // can have reached the tracker during the `get`, and the goal
            // would stay paused for good. A goal going already, or one that
            // ended, blocked or hit a limit meanwhile, is left as it is.
            if (replied?.status !== "paused") {
              return { summary: "", notPaused: true };
            }
          } else {
            if (goal === null) {
              return { summary: NO_GOAL_SUMMARY };
            }
            if (goal.status === "budget-limited") {
              return { summary: GOAL_BUDGET_REACHED_SUMMARY };
            }
          }
          return (await this.setGoalUnlessMissing(peer, { threadId, status: "active" }, budget))
            ? { summary: "" }
            : { summary: NO_GOAL_SUMMARY };
        }
        case "clear":
          return {
            summary: (await this.clearGoal(peer, threadId, budget)) ? "" : NO_GOAL_SUMMARY
          };
        default: {
          const exhaustive: never = command;
          throw new Error(`codex: unknown goal command ${JSON.stringify(exhaustive)}`);
        }
      }
    } catch (error) {
      throw goalCommandError(error);
    }
  }

  /**
   * Goals §6.2.4: bounded at `AGENT_HOST_DEADLINES.goalPauseMs` and never in
   * the interrupt's way — a refusal or an expiry is logged and the interrupt goes
   * out regardless. Awaited, because the pause must land before the interrupt
   * does: pause-then-interrupt is ordered per thread (goals §3.2).
   */
  private async pauseGoalBeforeInterrupt(): Promise<void> {
    const peer = this.peer;
    const providerThreadId = this.providerThreadId;
    if (
      this.goals.current?.status !== "active" ||
      peer === null ||
      peer.isClosed ||
      providerThreadId === null
    ) {
      return;
    }
    try {
      await this.setGoal(
        peer,
        { threadId: providerThreadId, status: "paused" },
        goalBudget("codex goal pause", this.goalDeadline("pauseMs"))
      );
    } catch (error) {
      this.options.context.logger.warn("codex: could not pause the goal before interrupting", {
        threadId: this.threadId,
        error: describeError(goalCommandError(error))
      });
    }
  }

  /**
   * `thread/goal/get`. A stale reply — a notification observed since, or the
   * resume snapshot not read yet — is never emitted, and the tracker's latest
   * word is answered instead (#8615's stale re-emit, goals §6.2.5). Any other
   * reply is observed: no notification follows a `get`, so a fold that fell
   * behind the provider catches up only here.
   */
  private async readGoal(
    peer: CodexPeer,
    threadId: string,
    budget: GoalBudget
  ): Promise<AgentGoal | null> {
    return (await this.readGoalReply(peer, threadId, budget)).goal;
  }

  /**
   * {@link readGoal}'s answer (`goal`), and the goal the reply itself carried
   * (`replied`: `null` for none, and for one this version cannot read) —
   * what Codex held as it answered. The two differ only when a notification
   * was observed during the `get`, and that notification can be OLDER than
   * the reply (goal notifications trail replies, fixtures README observation
   * 23): the tracker's word is what may be emitted, but a decision about the
   * goal as it stands — the host's conditional resume (goals §5.7) — is taken
   * on the reply.
   */
  private async readGoalReply(
    peer: CodexPeer,
    threadId: string,
    budget: GoalBudget
  ): Promise<{ goal: AgentGoal | null; replied: AgentGoal | null }> {
    const sentAt = this.goals.notificationCount;
    const response = await this.goalRequest(peer, "thread/goal/get", { threadId }, budget);
    const raw: unknown = (response as { goal?: unknown }).goal ?? null;
    const replied = raw === null ? null : agentGoalFromCodex(raw);
    if (this.goals.isStale(sentAt)) {
      return { goal: this.goals.current, replied };
    }
    if (raw === null) {
      this.emitGoal(this.goals.responded(null, sentAt));
      return { goal: null, replied };
    }
    if (replied === null) {
      // Refused rather than read as "no goal": a `set` would then skip the
      // clear and edit a goal the user never saw.
      throw new Error("codex answered with a goal this version cannot read");
    }
    this.emitGoal(this.goals.responded(replied, sentAt));
    return { goal: replied, replied };
  }

  /**
   * `thread/goal/set`. Its reply is NOT read for the goal: the set's own
   * `thread/goal/updated` follows and says the same — while a notification
   * queued before the set can trail the reply, so a goal read off the reply
   * would be overwritten by an older state for a moment, a `paused` → `resumed`
   * → `paused` flicker (fixtures README observation 23).
   */
  private async setGoal(
    peer: CodexPeer,
    params: CodexProtocol.v2.ThreadGoalSetParams,
    budget: GoalBudget
  ): Promise<void> {
    await this.goalRequest(peer, "thread/goal/set", params, budget);
  }

  /**
   * A status-only set, answered `false` when Codex refuses it for want of a
   * goal — "cannot update goal for thread …: no goal exists" (fixtures README
   * observation 23) — so `pause`/`resume` answer `No goal is set.` like every
   * other command rather than an error row quoting the provider.
   *
   * No notification follows a refusal, so it is the only word that the
   * thread has no goal: read like a `get` that found none. A fold that still
   * shows one — the chip offering Pause on a goal that is gone — is cleared
   * exactly as a `thread/goal/cleared` would clear it, unless a notification
   * since has made the refusal stale.
   */
  private async setGoalUnlessMissing(
    peer: CodexPeer,
    params: CodexProtocol.v2.ThreadGoalSetParams,
    budget: GoalBudget
  ): Promise<boolean> {
    const sentAt = this.goals.notificationCount;
    try {
      await this.setGoal(peer, params, budget);
      return true;
    } catch (error) {
      if (isNoGoalRefusal(error)) {
        this.emitGoal(this.goals.responded(null, sentAt));
        return false;
      }
      throw error;
    }
  }

  /**
   * Goals §4.6 `GoalCommandOptions.modelSelection`: Codex starts the goal's
   * turns itself, on the thread's own settings, so a model picked together
   * with the command must reach the thread BEFORE the goal request — the next
   * turn the user sends would be too late. `thread/settings/update` sets them
   * for subsequent turns, sticky like `turn/start`'s overrides (fixtures README
   * observation 10), and is spelled the way `sendTurn` spells those: the model
   * always, effort and service tier when the selection names them.
   *
   * Only when the selection differs from the one this session last applied —
   * model, effort or tier. Best-effort, inside the command's one deadline but
   * never more than half of what is left of it, so a wedged update still
   * leaves the goal request its turn: a refusal or an expiry is logged, the
   * session keeps the model it has, and the command goes on.
   */
  private async applyGoalModelSelection(
    peer: CodexPeer,
    threadId: string,
    selection: ModelSelection | undefined,
    budget: GoalBudget
  ): Promise<void> {
    if (selection === undefined || sameTurnSettings(this.modelSelection, selection)) {
      return;
    }
    const effort = selectedOptionOf(selection, "effort");
    const serviceTier = selectedOptionOf(selection, "serviceTier");
    try {
      await this.goalRequest(
        peer,
        "thread/settings/update",
        {
          threadId,
          model: selection.model,
          ...(effort !== undefined ? { effort } : {}),
          ...(serviceTier !== undefined ? { serviceTier } : {})
        },
        goalBudget(`${budget.label} (model)`, Math.floor(budget.remaining() / 2))
      );
      this.modelSelection = selection;
      this.normaliser.noteThreadSettings(selection.model, effort);
    } catch (error) {
      this.options.context.logger.warn("codex: could not apply the model picked with /goal", {
        threadId: this.threadId,
        model: selection.model,
        error: describeError(goalCommandError(error))
      });
    }
  }

  /**
   * `thread/goal/clear`: true when there was a goal to clear, whose
   * `thread/goal/cleared` follows and is the row. With nothing to clear no
   * notification comes, so that reply is the only word that the thread has
   * no goal — the one clear reply that is read.
   */
  private async clearGoal(peer: CodexPeer, threadId: string, budget: GoalBudget): Promise<boolean> {
    const sentAt = this.goals.notificationCount;
    const response = await this.goalRequest(peer, "thread/goal/clear", { threadId }, budget);
    const cleared = (response as { cleared?: unknown }).cleared === true;
    if (!cleared) {
      this.emitGoal(this.goals.responded(null, sentAt));
    }
    return cleared;
  }

  /**
   * One request inside `budget`: it gets what is left of the operation's one
   * deadline, and an expiry names the whole operation. An expiry fails the
   * request WITHOUT killing the child: a goal store slow to answer is not a
   * wedged turn, and killing the child would end the turn it is running.
   */
  private async goalRequest<
    TMethod extends
      | "thread/goal/get"
      | "thread/goal/set"
      | "thread/goal/clear"
      | "thread/settings/update"
  >(
    peer: CodexPeer,
    method: TMethod,
    params: ClientRequestParamsByMethod[TMethod],
    budget: GoalBudget
  ): Promise<ClientRequestResultsByMethod[TMethod]> {
    const timeoutMs = budget.remaining();
    if (timeoutMs <= 0) {
      throw new DeadlineExceededError(budget.label, budget.totalMs);
    }
    try {
      return await withDeadline(() => peer.request(method, params), {
        label: budget.label,
        timeoutMs,
        signal: this.options.context.signal
      });
    } catch (error) {
      if (error instanceof DeadlineExceededError) {
        throw new DeadlineExceededError(budget.label, budget.totalMs);
      }
      throw error;
    }
  }

  private goalDeadline(name: "commandMs" | "settleMs" | "pauseMs"): number {
    switch (name) {
      case "commandMs":
        return CODEX_GOAL_COMMAND_MS;
      case "settleMs":
        return CODEX_GOAL_SETTLE_MS;
      case "pauseMs":
        return AGENT_HOST_DEADLINES.goalPauseMs;
    }
  }

  /**
   * Resolves once this home's goal has settled (`CodexGoalTracker.settled`)
   * or `timeoutMs` has passed — never rejects: a snapshot that never comes
   * (an unreadable goal store) must not fail the command, only stop delaying
   * it. A reply the command then reads before the snapshot is stale.
   */
  private goalsSettled(timeoutMs: number): Promise<void> {
    if (this.goals.settled || timeoutMs <= 0) {
      return Promise.resolve();
    }
    return new Promise<void>((resolve) => {
      const waiter = (): void => {
        clearTimeout(timer);
        resolve();
      };
      const timer = setTimeout(() => {
        this.goalSettleWaiters.delete(waiter);
        resolve();
      }, timeoutMs);
      this.goalSettleWaiters.add(waiter);
    });
  }

  /** Wake the waiting commands once settled — or all of them, when the session is gone. */
  private releaseGoalWaiters(force = false): void {
    if (this.goalSettleWaiters.size === 0 || (!force && !this.goals.settled)) {
      return;
    }
    const waiters = [...this.goalSettleWaiters];
    this.goalSettleWaiters.clear();
    for (const waiter of waiters) {
      waiter();
    }
  }

  private emitGoal(payload: GoalUpdatedPayload | null): void {
    for (const draft of goalUpdatedEvents(payload)) {
      this.emit(draft);
    }
    this.refreshLivenessWatchdog();
  }

  /**
   * Goals §6.2.2: re-create, on this account's home, the unfinished goal the
   * resume snapshot (or a fresh thread) says it does not know. Only once the
   * thread is open — the snapshot can be read before the resume's own reply —
   * and only once.
   */
  private maybeCarryGoal(): void {
    if (this.providerThreadId === null) {
      return;
    }
    const goal = this.goals.takeCarry();
    if (goal !== null) {
      void this.carryGoal(goal);
    }
  }

  /**
   * The carried goal comes back through its own `thread/goal/updated`, which
   * the tracker names `restored` and which settles the carry.
   */
  private async carryGoal(goal: AgentGoal): Promise<void> {
    try {
      await this.setGoal(
        this.requirePeer(),
        { threadId: this.requireProviderThreadId(), ...codexGoalCarry(goal) },
        goalBudget("codex goal carry", this.goalDeadline("commandMs"))
      );
    } catch (error) {
      const detail = describeError(goalCommandError(error));
      this.options.context.logger.warn("codex: could not carry the goal to this account", {
        threadId: this.threadId,
        error: detail
      });
      if (this.exitHandled || this.hostInitiatedClose) {
        // The session is gone, and nothing more belongs on its stream.
        return;
      }
      // The new home has no goal, so the thread's is cleared — and the user
      // is told why rather than watching it vanish.
      this.emit({
        type: "runtime.warning",
        payload: {
          message: "Could not carry this thread's goal over to the new account, so it was cleared.",
          detail
        }
      });
      this.emitGoal(this.goals.carryFailed());
      this.releaseGoalWaiters();
    }
  }

  /** Stop the session on purpose. Settles everything first (§4.1). */
  async stop(): Promise<void> {
    if (this.closedPromise !== null) {
      return this.closedPromise;
    }
    this.hostInitiatedClose = true;
    this.closedPromise = (async () => {
      try {
        await this.interruptTurn();
      } catch {
        // A wedged interrupt must not stop the kill.
      }
      this.settlePendingRequests();
      this.peer?.close("session stopped");
      const child = this.child;
      if (child !== null && !child.hasExited()) {
        await child.kill();
      }
    })();
    return this.closedPromise;
  }

  // -------------------------------------------------------------------------
  // Thread open / resume
  // -------------------------------------------------------------------------

  /**
   * The name our server takes in this thread (`session-tools.ts`): `orquester`, unless the
   * thread's effective config — the account home and every trusted project layer down to the cwd,
   * as `config/read` with the cwd answers — already has one (a user's own, which an override of
   * the same name would be merged into). Without a grant nothing of ours is registered: "" (no
   * row is ours). A read that fails keeps `orquester` (logged).
   */
  private async resolveSessionToolsServerName(): Promise<void> {
    const deny = this.options.sessionTools?.deny ?? this.options.deniedMcpServers ?? [];
    if (this.options.sessionTools !== undefined || deny.length > 0) {
      let configured: string[] = [];
      try {
        const read = await this.bounded(
          () => this.requirePeer().request("config/read", { cwd: this.options.cwd }),
          AGENT_HOST_DEADLINES.sessionOpenMs,
          "config/read"
        );
        const servers = (read.config as { mcp_servers?: unknown } | null | undefined)?.mcp_servers;
        configured = servers !== null && typeof servers === "object" ? Object.keys(servers) : [];
        this.effectiveMcpServers = new Set(configured);
      } catch (error) {
        this.options.context.logger.warn("codex: could not read the thread's MCP servers; Orquester's keeps the name `orquester`", {
          threadId: this.threadId,
          error: describeError(error)
        });
      }
      if (this.options.sessionTools !== undefined) {
        this.sessionToolsServerName = codexSessionToolsServerName(configured);
        this.normaliser.sessionToolsServerName = this.sessionToolsServerName;
      }
    }
    if (this.options.sessionTools === undefined) {
      // No grant: nothing of ours is registered, so no live row is ours — a user's `orquester`
      // (or `orquester_session`) server is never taken for Orquester's.
      this.sessionToolsServerName = "";
      this.normaliser.sessionToolsServerName = "";
    }
  }

  /**
   * boxes (spec 2026-10-19 §7): `account/login/start` with `chatgptAuthTokens` — the broker's
   * access token and the account's `chatgptAccountId` (`AgentTokenGrant.extra`). Codex keeps them
   * in memory and asks `account/chatgptAuthTokens/refresh` when they stop working. A failure
   * fails the start: an app-server without a login cannot run a turn.
   */
  private async loginBox(box: CodexBoxLaunch): Promise<void> {
    const login = await this.boxTokens(box, null);
    await this.bounded(
      () =>
        this.requirePeer().request("account/login/start", {
          type: "chatgptAuthTokens",
          accessToken: login.accessToken,
          chatgptAccountId: login.chatgptAccountId,
          chatgptPlanType: login.chatgptPlanType
        }),
      AGENT_HOST_DEADLINES.handshakeMs,
      "account/login/start"
    );
  }

  /**
   * A brokered token in Codex's `chatgptAuthTokens` shape, remembered as the one the app-server
   * now holds. `rejected`: the token the app-server was refused with (a refresh request).
   */
  private async boxTokens(
    box: CodexBoxLaunch,
    previousAccountId: string | null,
    rejected: string | null = null
  ): Promise<{ accessToken: string; chatgptAccountId: string; chatgptPlanType: string | null }> {
    const grant = await box.launch.token(undefined, undefined, rejected ?? undefined);
    const chatgptAccountId = grant.extra?.chatgptAccountId ?? previousAccountId ?? "";
    if (chatgptAccountId.length === 0) {
      throw new Error("Orquester's login for this Codex account names no ChatGPT workspace, so it cannot be used in a box.");
    }
    this.boxAccessToken = grant.accessToken;
    return { accessToken: grant.accessToken, chatgptAccountId, chatgptPlanType: grant.extra?.chatgptPlanType ?? null };
  }

  /**
   * boxes (spec 2026-10-19 §8.4): the thread's effective MCP servers (`config/read` with its cwd)
   * planned for the box — every one that must run, or be reached, on the host is bridged.
   * A read that fails leaves them as the box's config has them (logged), never the start failed.
   */
  private async resolveBoxMcpServers(box: CodexBoxLaunch): Promise<void> {
    let servers: Record<string, unknown> = {};
    try {
      const read = await this.bounded(
        () => this.requirePeer().request("config/read", { cwd: this.options.cwd }),
        AGENT_HOST_DEADLINES.sessionOpenMs,
        "config/read"
      );
      const found = (read.config as { mcp_servers?: unknown } | null | undefined)?.mcp_servers;
      if (found !== null && typeof found === "object") servers = found as Record<string, unknown>;
    } catch (error) {
      this.options.context.logger.warn("codex: could not read the thread's MCP servers; they run in the box as configured there", {
        threadId: this.threadId,
        error: describeError(error)
      });
      return;
    }
    const ours = this.sessionToolsServerName;
    // The NAMES are the box's effective set; each DEFINITION is the host's `config.toml` table
    // when it has one (the box's copy is the sync's, every secret blanked), else the box's own
    // (a project's `.codex/config.toml`, which lives in the box).
    const hostServers = await this.readHostMcpServers(box);
    const specs = Object.entries(servers).flatMap(([name, entry]) => {
      if (name === ours) return [];
      if (typeof entry === "object" && entry !== null && (entry as { enabled?: unknown }).enabled === false) return [];
      const spec = tomlMcpSpec(name, hostServers[name] ?? entry, this.options.env);
      return spec === null ? [] : [spec];
    });
    const plan = await box.launch.bridgeMcpServers(specs);
    this.boxMcpOverrides = codexBoxMcpOverrides(
      plan.bridged.map((server) => ({
        name: server.name,
        command: server.command,
        args: server.args,
        transport: server.target.transport,
        envKeys: server.target.transport === "stdio" ? Object.keys(server.target.env) : []
      })),
      plan.inBox.map((server) => ({
        name: server.name,
        transport: server.transport,
        ...(server.env !== undefined ? { env: server.env } : {}),
        ...(server.headers !== undefined ? { headers: server.headers } : {})
      }))
    );
  }

  /**
   * The `mcp_servers` tables of the host's `config.toml` behind the box's CODEX_HOME. A missing
   * file is an empty set; one that does not read or parse is logged and an empty set too (the
   * box's definitions are used, as before).
   */
  private async readHostMcpServers(box: CodexBoxLaunch): Promise<Record<string, unknown>> {
    if (box.hostCodexHome === undefined) return {};
    let text: string;
    try {
      text = await readFile(join(box.hostCodexHome, "config.toml"), "utf8");
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") {
        this.options.context.logger.warn("codex: could not read this account's config.toml for the box's MCP servers", {
          threadId: this.threadId,
          error: describeError(error)
        });
      }
      return {};
    }
    try {
      const servers = (parseToml(text) as { mcp_servers?: unknown }).mcp_servers;
      return typeof servers === "object" && servers !== null && !Array.isArray(servers) ? (servers as Record<string, unknown>) : {};
    } catch (error) {
      this.options.context.logger.warn("codex: this account's config.toml does not parse; the box's MCP server definitions are used", {
        threadId: this.threadId,
        error: describeError(error)
      });
      return {};
    }
  }

  /** The session's own server, under the name it has in this thread. */
  private sessionToolsLaunch(): CodexSessionToolsLaunch | undefined {
    const tools = this.options.sessionTools;
    if (tools === undefined) return undefined;
    return {
      ...tools,
      ...(this.sessionToolsServerName ? { serverName: this.sessionToolsServerName } : {}),
      ...(this.effectiveMcpServers !== undefined ? { configured: this.effectiveMcpServers } : {})
    };
  }

  /**
   * A profile thread: which skills of this cwd are not the profile's (`profile.ts`), from a fresh
   * `skills/list`. Run at every session start, so `thread/resume` re-sends them too (thread config
   * is not persisted). A list that fails fails the start: the thread would load global skills.
   */
  private async resolveProfileSkills(profile: CodexProfileLaunch): Promise<void> {
    let listed: CodexProtocol.v2.SkillsListResponse;
    try {
      listed = await this.bounded(
        () => this.requirePeer().request("skills/list", { cwds: [this.options.cwd] }),
        AGENT_HOST_DEADLINES.sessionOpenMs,
        "skills/list"
      );
    } catch (error) {
      throw new Error(
        `This chat's Agent Profile could not be applied: Codex did not list its skills (${describeError(error)}), so the agent was not started.`
      );
    }
    const disabled = codexProfileSkillDisables(listed.data, profile);
    this.profileSkillsConfig = codexProfileSkillsConfig(disabled);
    // What this thread loads, for its composer (`catalog()`): the listing minus the switched-off
    // ones, filtered BEFORE the by-name dedupe so a Global skill never shadows the profile's.
    const off = new Set(disabled);
    this.profileSkills = skillsFromList(
      { data: listed.data.map((entry) => ({ ...entry, skills: entry.skills.filter((skill) => !off.has(skill.path)) })) },
      this.options.cwd
    );
  }

  /**
   * A profile thread's own catalog (`AgentAdapter.sessionCatalog`): the skills its last start
   * listed minus the ones it switched off, and the host's own Codex commands (Codex has no command
   * catalogue). `null` for a Global thread, before the listing, or once the session is gone.
   */
  catalog(): SessionCatalog | null {
    if (this.profileSkills === undefined || !this.isLive) return null;
    return { slashCommands: [...CODEX_SLASH_COMMANDS], skills: [...this.profileSkills] };
  }

  /**
   * `{config}` for `thread/start`/`thread/resume`: the `orquester` server (or the denials), a
   * profile thread's skill switch-offs and the model's context limit — or nothing.
   */
  private sessionToolsThreadConfig(): { config?: NonNullable<CodexProtocol.v2.ThreadStartParams["config"]> } {
    const tools = this.sessionToolsLaunch();
    // Every denied name is addressed, whatever its characters, and harmlessly where this
    // thread's config does not have it (`session-tools.ts`).
    const config = {
      ...(tools !== undefined
        ? codexSessionToolsConfig(tools, this.boxMcpOverrides)
        : codexDenyConfig(this.options.deniedMcpServers ?? [], "", this.effectiveMcpServers, this.boxMcpOverrides)),
      // Its own top-level key (`skills`), never one of the `mcp_servers` ones above.
      ...this.profileSkillsConfig,
      ...this.options.autoCompact
    };
    return Object.keys(config).length > 0 ? { config } : {};
  }


  private async openThread(): Promise<void> {
    const peer = this.requirePeer();
    const config = runtimeModeToThreadConfig(this.runtimeMode);
    const cursor = parseResumeCursor(this.options.resumeCursor);
    if (cursor === null && this.options.requireResume) {
      throw new Error("Cannot rewind without a saved Codex conversation.");
    }

    if (cursor !== null) {
      // Every resume sends the thread's goal as a snapshot right after its
      // reply (fixture 07) — and it can be read off the wire before the reply
      // itself is, so the tracker is told first (goals §6.2.2).
      this.goals.expectResumeSnapshot();
      try {
        const resumed = await this.bounded(
          () =>
            peer.request("thread/resume", {
              threadId: cursor.threadId,
              cwd: this.options.cwd,
              ...this.sessionToolsThreadConfig(),
              approvalPolicy: config.approvalPolicy,
              approvalsReviewer: config.approvalsReviewer,
              sandbox: config.sandbox,
              model: this.modelSelection.model,
              // The documented path for paginated threads — full-history
              // hydration is deprecated (fixtures README observation 17).
              excludeTurns: true
            }),
          AGENT_HOST_DEADLINES.sessionOpenMs,
          "thread/resume"
        );
        this.providerThreadId = resumed.thread.id;
        this.historyMode = resumed.thread.historyMode;
        this.announceThread(resumed.thread.id);
        // A carry the snapshot asked for before this reply was read goes now.
        this.maybeCarryGoal();
        return;
      } catch (error) {
        this.goals.cancelResumeSnapshot();
        if (this.options.requireResume) throw error;
        // A resume that fails falls back to a FRESH thread rather than failing
        // the session (§4.5). T3 decides this with an English-substring
        // matcher over the error message; that matcher was never exercised on
        // this CLI (fixtures README observation 17) and the brief forbids
        // copying it, so the fallback is unconditional and the user is told.
        // `runtime.error`, NOT a warning: a warning renders tone `info` and
        // this row got buried among the host's bubblewrap notices while the
        // user believed they had reopened their conversation (E2E E5/E19).
        // Losing the conversation is the loudest thing this adapter can say
        // short of refusing — and refusing is the host's call, since the usual
        // cause is another LIVE session still holding that provider thread.
        this.emit({
          type: "runtime.error",
          payload: {
            message:
              "Could not resume this Codex conversation — a NEW, empty one was started instead. The old conversation may still be open in another tab.",
            class: "provider_error",
            detail: describeError(error)
          }
        });
      }
    }

    const started = await this.bounded(
      () =>
        peer.request("thread/start", {
          cwd: this.options.cwd,
          ...this.sessionToolsThreadConfig(),
          approvalPolicy: config.approvalPolicy,
          approvalsReviewer: config.approvalsReviewer,
          sandbox: config.sandbox,
          model: this.modelSelection.model
        }),
      AGENT_HOST_DEADLINES.sessionOpenMs,
      "thread/start"
    ).catch((error: unknown) => {
      // Codex names the server whose settings it refused (`… in \`mcp_servers.<name>\``): say what
      // Orquester sent it for, and what to look at.
      const detail = describeError(error);
      if (/mcp_servers\./.test(detail)) {
        throw new Error(
          `Codex refused the MCP settings Orquester sent for this chat (${detail.trim()}). Orquester switches off, in its chats, MCP servers that point at Orquester; check that server's definition in your Codex config (or the project's .codex/config.toml), then send your message again.`
        );
      }
      throw error;
    });
    // NOT `{threadId}` — `result.thread.id` (fixtures README observation 1).
    this.providerThreadId = started.thread.id;
    this.historyMode = started.thread.historyMode;
    this.announceThread(started.thread.id);
    // A new thread has no goal and sends no snapshot, so whatever goal the
    // fold still shows is gone — or, on an account switch, carried (goals
    // §6.2.2).
    this.emitGoal(this.goals.freshThread());
    this.maybeCarryGoal();
    this.releaseGoalWaiters();
  }

  /**
   * Page `thread/turns/list` newest-first — the server's default direction —
   * through the requested turn (and its predecessor for a legacy fork),
   * or until the limit or the end of history. At most `MAX_TURN_PAGES` pages.
   *
   * `withItems: false` leaves `itemsView` out, so the server answers its
   * default `summary` view (fixture 12): the ids without every item's payload.
   */
  private async listTurns(
    limit = TURNS_PAGE_SIZE,
    options: { through?: string; includePrevious?: boolean; withItems?: boolean; threadId?: string } = {}
  ): Promise<CodexProtocol.v2.Turn[]> {
    const peer = this.requirePeer();
    const providerThreadId = options.threadId ?? this.requireProviderThreadId();
    const withItems = options.withItems ?? true;
    const turns: CodexProtocol.v2.Turn[] = [];
    let cursor: string | null = null;
    for (let page = 0; page < MAX_TURN_PAGES && turns.length < limit; page += 1) {
      const response: CodexProtocol.v2.ThreadTurnsListResponse = await this.bounded(
        () =>
          peer.request("thread/turns/list", {
            threadId: providerThreadId,
            limit: Math.min(TURNS_PAGE_SIZE, limit - turns.length),
            ...(cursor !== null ? { cursor } : {}),
            ...(withItems ? { itemsView: "full" as const } : {})
          }),
        AGENT_HOST_DEADLINES.sessionOpenMs,
        "thread/turns/list"
      );
      turns.push(...response.data);
      if (options.through !== undefined) {
        const index = turns.findIndex((turn) => turn.id === options.through);
        if (index >= 0 && (!options.includePrevious || index + 1 < turns.length)) break;
      }
      cursor = response.nextCursor;
      if (cursor === null) {
        break;
      }
    }
    return turns;
  }

  // -------------------------------------------------------------------------
  // Inbound
  // -------------------------------------------------------------------------

  /**
   * One notification, through the MCP App hold. A completed `mcpToolCall` of
   * this thread whose tool names a `ui://` resource is the one exception to
   * "handled as it arrives": its resource is read first (bounded), and the
   * call's completion is written with the app — every frame behind it waits
   * meanwhile ({@link McpAppFrameHold}).
   */
  private receiveNotification(method: ServerNotificationMethod, params: unknown): void {
    if (this.frames.offer(() => this.receiveNotification(method, params))) {
      return;
    }
    const image = this.imageGenerationOf(method, params);
    if (image !== null) {
      this.receiveGeneratedImage(method, params, image);
      return;
    }
    const app = this.appCallOf(method, params);
    if (app === null) {
      this.handleNotification(method, params);
      return;
    }
    // Read moments ago in this session: the same snapshot, without a pause.
    const readKey = `${app.server}\u0000${app.resourceUri}`;
    const recent = this.appReads.get(readKey);
    if (recent !== undefined) {
      this.handleNotification(method, params, withMcpApp(app.itemId, mcpAppReferenceForCall(recent, app)));
      return;
    }
    this.frames.hold(
      (signal) =>
        captureMcpApp({
          context: this.options.context,
          ...(this.options.mcpAppSnapshots !== undefined ? { snapshots: this.options.mcpAppSnapshots } : {}),
          threadId: this.threadId,
          server: app.server,
          tool: app.tool,
          resourceUri: app.resourceUri,
          signal,
          read: async () =>
            (
              await this.requirePeer().request("mcpServer/resource/read", {
                threadId: app.providerThreadId,
                // The originating call: Codex selects the resource's app by it.
                originCallId: app.itemId,
                server: app.server,
                uri: app.resourceUri
              })
            ).contents
        }),
      (mcpApp) => {
        if (mcpApp !== undefined) {
          this.appReads.set(readKey, mcpApp);
        }
        this.handleNotification(method, params, mcpApp === undefined ? undefined : withMcpApp(app.itemId, mcpApp));
      }
    );
  }

  /**
   * A completed `imageGeneration` item that is not a failure the provider
   * reported (that one's row is classified whole): its picture is stored
   * before its row is written. Any thread's — a collab child's image is a row
   * of the child's, under its namespaced id.
   */
  private imageGenerationOf(
    method: ServerNotificationMethod,
    params: unknown
  ): { item: CodexImageGenerationItem; providerThreadId: string } | null {
    if (method !== "item/completed") {
      return null;
    }
    const p = params as CodexProtocol.v2.ItemCompletedNotification;
    const item = p.item;
    if (item.type !== "imageGeneration" || item.failure !== null || item.status === "failed") {
      return null;
    }
    return { item, providerThreadId: p.threadId };
  }

  /**
   * Codex's own image (design 2026-11-10 §9.4): store the picture as a thread
   * attachment behind the frame hold — every later frame waits, so the row
   * keeps its place ahead of the reply and the turn's end — then write the
   * completion with the reference (`data.imageRef`), or `failed` with the
   * reason. The bytes never reach the event.
   */
  private receiveGeneratedImage(
    method: ServerNotificationMethod,
    params: unknown,
    image: { item: CodexImageGenerationItem; providerThreadId: string }
  ): void {
    const { item, providerThreadId } = image;
    const ids = new Set([item.id, childItemId(providerThreadId, item.id)]);
    const key = `${providerThreadId}\u0000${item.id}`;
    const known = this.storedImages.get(key);
    if (known !== undefined) {
      this.handleNotification(method, params, withImageOutcome(ids, known));
      return;
    }
    if (!hasImageSource(item)) {
      this.handleNotification(method, params, withImageOutcome(ids, { failure: NO_IMAGE }));
      return;
    }
    if (!this.frames.canCapture) {
      // The session is closing: nothing may wait, and the picture is not kept.
      this.handleNotification(method, params, withImageOutcome(ids, { failure: IMAGE_NOT_SAVED }));
      return;
    }
    this.frames.hold(
      (signal) =>
        storeCodexImage({
          context: this.options.context,
          threadId: this.threadId,
          item,
          // A box's CODEX_HOME is the box's path, never readable here.
          ...(this.options.codexHome !== undefined && this.options.box === undefined
            ? { codexHome: this.options.codexHome }
            : {}),
          signal
        }),
      (outcome) => {
        const settled = outcome ?? { failure: IMAGE_NOT_SAVED };
        if ("imageRef" in settled) {
          this.storedImages.set(key, settled);
          while (this.storedImages.size > 256) {
            const oldest = this.storedImages.keys().next().value;
            if (oldest === undefined) break;
            this.storedImages.delete(oldest);
          }
        }
        this.handleNotification(method, params, withImageOutcome(ids, settled));
      }
    );
  }

  /**
   * The app a notification's completed call names, when it is one to capture:
   * this thread's own (a collab child's calls are rows of the child's), the
   * call succeeded, and its tool names a `ui://` resource — on
   * `appContext.resourceUri`, or the deprecated `mcpAppResourceUri`. A
   * session-tools server's call (Orquester's own `orquester`, design
   * 2026-10-14 §1) is never one: its pages are `visual` rows, not apps.
   */
  private appCallOf(
    method: ServerNotificationMethod,
    params: unknown
  ): { itemId: string; server: string; tool: string; resourceUri: string; providerThreadId: string } | null {
    if (method !== "item/completed" || !this.frames.canCapture || this.options.context.storeAttachment === undefined) {
      return null;
    }
    const p = params as CodexProtocol.v2.ItemCompletedNotification;
    const item = p.item;
    if (
      item.type !== "mcpToolCall" ||
      item.status !== "completed" ||
      item.result === null ||
      item.error !== null ||
      (this.sessionToolsServerName !== undefined ? item.server === this.sessionToolsServerName : isSessionToolsServerName(item.server)) ||
      this.providerThreadId === null ||
      p.threadId !== this.providerThreadId
    ) {
      return null;
    }
    const resourceUri = item.appContext?.resourceUri ?? item.mcpAppResourceUri;
    if (typeof resourceUri !== "string" || !resourceUri.startsWith(MCP_APP_RESOURCE_SCHEME)) {
      return null;
    }
    return {
      itemId: item.id,
      server: item.server,
      tool: item.tool,
      resourceUri,
      providerThreadId: this.providerThreadId
    };
  }

  private handleNotification(
    method: ServerNotificationMethod,
    params: unknown,
    patch?: (draft: RuntimeEventDraft) => RuntimeEventDraft
  ): void {
    // Any observable progress refreshes the liveness window (§3.1).
    this.noteActivity();

    // The SESSION's own stateful branches below must be gated on the thread
    // too, not just the normaliser's: a collab child's `turn/started` would
    // otherwise overwrite `activeTurnId` and flip the session to `running`
    // even though the child's events never reach the parent's timeline
    // (R3 finding 2 — this is the half that hides behind the normaliser fix).
    const about = notificationThreadId(method, params);
    const isOurs =
      this.providerThreadId === null || about === null || about === this.providerThreadId;

    // What ends the wait on a card nobody answered (`withdrawRequests`). A
    // collab child's end is settled before anything else it writes — its
    // abandoned calls, its task row — as a Stop settles cards first: its own
    // turn's end for the cards that turn raised, its thread's close for all of
    // its cards. The server naming a card resolved ends that card, the
    // parent's own included. The parent's own end is below, after its drafts.
    if (method === "turn/completed" && !isOurs && about !== null) {
      const ended = (params as CodexProtocol.v2.TurnCompletedNotification).turn.id;
      this.withdrawRequests(
        "the child's turn ended",
        (request) => request.childThreadId === about && request.providerTurnId === ended
      );
    } else if (method === "thread/closed" && !isOurs && about !== null) {
      this.withdrawRequests("the child's thread closed", (request) => request.childThreadId === about);
    } else if (method === "serverRequest/resolved") {
      const resolvedId = (params as { requestId?: unknown } | null | undefined)?.requestId;
      if (typeof resolvedId === "number" || typeof resolvedId === "string") {
        this.withdrawRequests(
          "the server resolved it",
          (request) => request.providerRequestId === String(resolvedId)
        );
      }
    }

    for (const raw of this.normaliser.notification(method, params)) {
      const draft = patch === undefined ? raw : patch(raw);
      if (draft.type === "thread.started") {
        this.announceThread(draft.payload.providerThreadId);
        continue;
      }
      this.trackTask(draft);
      this.rememberFileChange(draft);
      this.emit(draft);
      const denied = this.toolDeniedFor(draft);
      if (denied !== null) {
        this.emit(denied);
      }
    }

    if (method === "turn/started" && isOurs) {
      const p = params as CodexProtocol.v2.TurnStartedNotification;
      this.activeTurnId = p.turn.id;
      this.setStatus("running");
      this.armLivenessWatchdog();
      // The resume's goal snapshot goes out before any turn — the server
      // sends it ahead of its own idle continuation — so a snapshot that has
      // not come by now is not coming (goals §6.2.2).
      this.goals.cancelResumeSnapshot();
    } else if (method === "turn/completed" && isOurs) {
      const p = params as CodexProtocol.v2.TurnCompletedNotification;
      if (this.activeTurnId === p.turn.id) {
        this.activeTurnId = null;
        this.setStatus("ready");
        this.disarmLivenessWatchdog();
        // A settled turn's per-item bookkeeping is dead weight: `askedItemIds`
        // is otherwise pruned only when an item completes `declined`, so every
        // APPROVED command left a permanent entry (Q1 finding 19). This
        // thread's own only: a collab child's card can outlive this turn.
        this.askedItemIds.clear();
        this.fileChangesByItem.clear();
      }
      // The wait on this turn's own cards ended with it. After the turn's end
      // is written, so the host's own dismissal of a stranded question on it
      // (§6.2) is that question's one row — the host writes no second
      // (`repeatsHostClosure`) — and an approval gets its "Request cancelled".
      this.withdrawRequests(
        "the turn ended",
        (request) => request.childThreadId === undefined && request.providerTurnId === p.turn.id
      );
    } else if (method === "thread/closed" && isOurs) {
      // A closed thread takes no answer: every card of its own still parked.
      this.withdrawRequests("the thread closed", (request) => request.childThreadId === undefined);
    } else if ((method === "turn/completed" || method === "thread/closed") && !isOurs && about !== null) {
      // A collab child's own turn ended, or its thread closed: every call it
      // asked about has ended with it, so its bookkeeping is dead weight now.
      this.childRequests.delete(about);
    } else if (method === "error" && isOurs) {
      const p = params as CodexProtocol.v2.ErrorNotification;
      if (!p.willRetry) {
        this.lastError = presentableError(p.error.message);
      }
    } else if (method === "mcpServer/startupStatus/updated") {
      // Pure noise on the timeline (190 across the captures), but it is the
      // one live signal that MCP is configured, which gates the before-turn
      // reload (R3 finding 10). The thread's own `orquester` server is not
      // the user's config and needs no reload (a reload keeps it — verified
      // on 0.159.0 — but it would cost every turn a round trip for nothing).
      const name = (params as { name?: unknown } | null)?.name;
      if (!(this.options.sessionTools !== undefined && name === (this.sessionToolsServerName || SESSION_TOOLS_SERVER_NAME))) {
        this.sawMcpServer = true;
      }
      // A server (re)started: its tools may have changed.
      this.appTools.clear();
    }

    // A resume snapshot read after the thread opened may have asked for a
    // carry (goals §6.2.2); a goal that stopped being active hands a running
    // turn back to the watchdog; and a `/goal` waiting for this home's goal to
    // settle may go now (fix round 1).
    this.maybeCarryGoal();
    this.refreshLivenessWatchdog();
    this.releaseGoalWaiters();
  }

  /**
   * The five server→client requests §4.5 names, and nothing else.
   *
   * Everything unhandled — including `item/fileRead/requestApproval` and
   * `account/chatgptAuthTokens/refresh` — is refused `-32601`, which the
   * server treats as "the model was refused", never as a protocol violation
   * (fixtures README observation 14).
   */
  private async handleServerRequest(
    request: CodexServerRequest
  ): Promise<ServerRequestResultsByMethod[ServerRequestMethod]> {
    this.noteActivity();
    const raw = {
      source: CODEX_RAW_REQUEST,
      method: request.method,
      payload: request.params
    } as const;

    switch (request.method) {
      case "item/commandExecution/requestApproval": {
        const params = request.params as CodexProtocol.v2.CommandExecutionRequestApprovalParams;
        const unknown = unknownAvailableDecisions(params.availableDecisions);
        if (unknown.length > 0) {
          this.emit({
            type: "runtime.warning",
            payload: { message: `codex advertised unknown approval decisions: ${unknown.join(", ")}` }
          });
        }
        const decision = await this.parkApproval({
          method: request.method,
          threadId: params.threadId,
          turnId: params.turnId,
          itemId: params.itemId,
          providerRequestId: String(request.id),
          detail: params.command ?? undefined,
          // Codex's own "why" (a request for network access, say): the card's reason line.
          ...(typeof params.reason === "string" && params.reason.trim().length > 0
            ? { reason: params.reason.trim() }
            : {}),
          options:
            approvalOptionsFromAvailableDecisions(params.availableDecisions) ??
            [...DEFAULT_APPROVAL_OPTIONS],
          args: {
            command: params.command,
            cwd: params.cwd,
            commandActions: params.commandActions,
            reason: params.reason,
            kind: params.kind
          },
          raw
        });
        return {
          decision: toCommandDecision(decision, params.proposedExecpolicyAmendment)
        } satisfies CodexProtocol.v2.CommandExecutionRequestApprovalResponse;
      }

      case "item/fileChange/requestApproval": {
        // Much thinner than the command shape and carries NO diff: the diff is
        // on the `item/started` `fileChange` item that precedes it, so a card
        // must be rendered by joining on `itemId` (fixtures README obs. 2).
        const params = request.params as CodexProtocol.v2.FileChangeRequestApprovalParams;
        // THE JOIN (E2E E7): without it the card renders its own type name and
        // the user approves a write they cannot see. A collab child's item is
        // remembered in the child's own bookkeeping, under its namespaced id.
        const rowItemId = this.rowItemId(params.threadId, params.itemId);
        const remembered = this.requestsOf(params.threadId, false)?.fileChanges;
        const changes = remembered?.get(rowItemId) ?? [];
        remembered?.delete(rowItemId);
        const decision = await this.parkApproval({
          method: request.method,
          threadId: params.threadId,
          turnId: params.turnId,
          itemId: params.itemId,
          providerRequestId: String(request.id),
          detail: fileChangeDetail(changes, params.reason ?? undefined),
          options: [...DEFAULT_APPROVAL_OPTIONS],
          // The card renders the diff from here; `changes` is the same shape
          // the `file_change` item carries, so one renderer serves both.
          args: {
            changes,
            grantRoot: params.grantRoot,
            ...(params.reason !== null && params.reason !== undefined
              ? { reason: params.reason }
              : {})
          },
          raw
        });
        return {
          decision: toFileChangeDecision(decision)
        } satisfies CodexProtocol.v2.FileChangeRequestApprovalResponse;
      }

      case "mcpServer/elicitation/request": {
        const params = request.params as CodexProtocol.v2.McpServerElicitationRequestParams;
        if (params.mode !== "form" && params.mode !== "openai/form" && params.mode !== "openaiForm") {
          // `openai/userVerification` and `url` modes are real MCP forms, not
          // approvals, and nothing in this UI can render them. Declining is
          // the documented-safe answer.
          this.emit({
            type: "runtime.warning",
            payload: { message: `Declined an unsupported MCP elicitation (${params.mode}).` }
          });
          return {
            action: "decline",
            content: null,
            _meta: null
          } satisfies CodexProtocol.v2.McpServerElicitationRequestResponse;
        }
        // `mode: "form"` alone does NOT mean "approval" — it is also how a
        // genuine MCP form arrives. `_meta.codex_approval_kind` is what tells
        // the two apart (fixtures README obs. 12). Rendering a real form as
        // Approve/Decline would answer it `content: null`, i.e. the MCP server
        // gets an *accepted* elicitation with none of the fields it asked for
        // (R3 finding 11). We can only answer the approval flavour.
        const elicitation = describeElicitation(params);
        if (!elicitation.isApproval) {
          this.emit({
            type: "runtime.warning",
            payload: {
              message: `Declined an MCP form from "${params.serverName}": Orquester cannot render provider forms, only approvals.`,
              detail: { mode: params.mode }
            }
          });
          return {
            action: "decline",
            content: null,
            _meta: null
          } satisfies CodexProtocol.v2.McpServerElicitationRequestResponse;
        }
        const decision = await this.parkApproval({
          method: request.method,
          threadId: params.threadId,
          ...(params.turnId !== null ? { turnId: params.turnId } : {}),
          providerRequestId: String(request.id),
          // `message` is the provider's own wording and is the card's title.
          detail: params.message,
          appName: params.serverName,
          // `_meta.persist` is the provider telling us which scopes it would
          // accept, so the card never offers one the server would refuse
          // (fixtures README obs. 12; R3 finding 11).
          options: elicitation.options,
          args: { meta: params._meta, serverName: params.serverName },
          raw
        });
        return {
          action: toElicitationAction(decision),
          content: null,
          _meta: null
        } satisfies CodexProtocol.v2.McpServerElicitationRequestResponse;
      }

      case "item/permissions/requestApproval": {
        const params = request.params as CodexProtocol.v2.PermissionsRequestApprovalParams;
        const decision = await this.parkApproval({
          method: request.method,
          threadId: params.threadId,
          turnId: params.turnId,
          itemId: params.itemId,
          providerRequestId: String(request.id),
          ...(params.reason !== null ? { detail: params.reason } : {}),
          options: [...DEFAULT_APPROVAL_OPTIONS],
          args: { permissions: params.permissions, cwd: params.cwd },
          raw
        });
        return toPermissionsResponse(decision, params.permissions);
      }

      case "item/tool/requestUserInput": {
        const params = request.params as CodexProtocol.v2.ToolRequestUserInputParams;
        const questions = toUserInputQuestions(params.questions);
        // §4.5 maps a **per-question** validation failure to `invalidParams`.
        // Answering a partially filtered request would tell the model the
        // dropped question simply did not exist, and it would then proceed on
        // an answer it never got (R3 finding 12). Refusing the whole request is
        // documented-safe: the server reads it as "the model was refused"
        // (fixtures README obs. 14), never as a protocol violation.
        if (questions.length !== params.questions.length) {
          throw CodexRequestRefusal.invalidParams(
            questions.length === 0
              ? "no answerable questions in the request"
              : `${params.questions.length - questions.length} of ${params.questions.length} questions could not be rendered`
          );
        }
        const requestId = this.nextRequestId();
        // Stamped once, so the request and its resolution agree: a collab
        // child's question rides NO turn (`questionTurnId`); the provider's
        // turn stays its ref either way.
        const turnId = this.questionTurnId(params.threadId, params.turnId);
        const childThreadId = this.isChildThread(params.threadId) ? params.threadId : undefined;
        // The ONE emitter of the card's resolution row, exactly as
        // `parkApproval` has it — `settlePendingRequests` must not emit a
        // second row for the same requestId (Q1 finding 17).
        const resolved = (answers: Record<string, unknown>, withdrawn: boolean): void => {
          this.emit({
            type: "user-input.resolved",
            payload: { answers, ...(withdrawn ? { withdrawn: true as const } : {}) },
            ...(turnId !== undefined ? { turnId } : {}),
            requestId,
            raw
          });
        };
        const answers = await new Promise<Record<string, unknown>>((resolve, reject) => {
          this.pendingUserInputs.set(requestId, {
            requestId,
            providerRequestId: String(request.id),
            ...(childThreadId !== undefined ? { childThreadId } : {}),
            providerTurnId: params.turnId,
            settle: (answered) => {
              resolved(answered, false);
              resolve(answered);
            },
            cancel: () => {
              resolved({}, true);
              resolve({});
            },
            withdraw: (reason) => {
              resolved({}, true);
              reject(new CodexRequestWithdrawn(reason));
            },
            fail: (error) => {
              resolved({}, true);
              reject(error);
            }
          });
          this.emit({
            type: "user-input.requested",
            payload: {
              questions,
              dismissible: !params.isBlocking,
              // The provider's own signal, beside our derivation of it.
              isBlocking: params.isBlocking
            },
            ...(turnId !== undefined ? { turnId } : {}),
            itemId: params.itemId,
            requestId,
            providerRefs: {
              providerTurnId: params.turnId,
              providerItemId: params.itemId,
              providerRequestId: String(request.id)
            },
            raw
          });
          this.disarmIfIdle();
        });
        return {
          answers: toCodexAnswers(questions, answers)
        } satisfies CodexProtocol.v2.ToolRequestUserInputResponse;
      }

      // boxes (spec 2026-10-19 §7): the box's app-server was logged in with `chatgptAuthTokens`
      // and its token stopped working — a fresh one from the broker, which renews the token the
      // app-server holds rather than answering it again. On the host it is still refused
      // (`-32601`): a host app-server refreshes its own login.
      case "account/chatgptAuthTokens/refresh": {
        const box = this.options.box;
        if (box === undefined) throw CodexRequestRefusal.methodNotFound(request.method);
        const params = request.params as CodexProtocol.v2.ChatgptAuthTokensRefreshParams;
        const tokens = await this.boxTokens(box, params.previousAccountId ?? null, this.boxAccessToken);
        return tokens satisfies CodexProtocol.v2.ChatgptAuthTokensRefreshResponse;
      }

      default:
        throw CodexRequestRefusal.methodNotFound(request.method);
    }
  }

  private parkApproval(input: {
    method: string;
    /** The thread the request is about: this one, or a collab child's (§4.5). */
    threadId?: string;
    turnId?: string;
    itemId?: string;
    providerRequestId: string;
    detail?: string;
    reason?: string;
    appName?: string;
    options: ApprovalOption[];
    args?: unknown;
    raw: { source: "codex.app-server.request"; method: string; payload: unknown };
  }): Promise<ApprovalDecision> {
    const requestId = this.nextRequestId();
    const requestType = canonicalRequestType(input.method);
    // The turn the card's rows ride: the request's own, or — a collab child's
    // — the parent turn live as it arrives (`requestTurnId`).
    const turnId = this.requestTurnId(input.threadId, input.turnId);
    // A collab child's card ends with the child's wait (`withdrawRequests`).
    const childThreadId = this.isChildThread(input.threadId) ? input.threadId : undefined;
    // The card's one resolution row, answered or withdrawn, with the stamps it
    // was opened with.
    const resolved = (decision: ApprovalDecision, withdrawn: boolean): void => {
      this.emit({
        type: "request.resolved",
        payload: { requestType, decision, ...(withdrawn ? { withdrawn: true as const } : {}) },
        ...(turnId !== undefined ? { turnId } : {}),
        ...(input.itemId !== undefined ? { itemId: input.itemId } : {}),
        requestId,
        raw: input.raw
      });
    };
    return new Promise<ApprovalDecision>((resolve, reject) => {
      this.pendingApprovals.set(requestId, {
        requestId,
        method: input.method,
        providerRequestId: input.providerRequestId,
        ...(childThreadId !== undefined ? { childThreadId } : {}),
        ...(input.turnId !== undefined ? { providerTurnId: input.turnId } : {}),
        settle: (decision) => {
          resolved(decision, false);
          resolve(decision);
        },
        cancel: () => {
          resolved("cancel", true);
          resolve("cancel");
        },
        withdraw: (reason) => {
          resolved("cancel", true);
          reject(new CodexRequestWithdrawn(reason));
        },
        fail: (error) => {
          resolved("cancel", true);
          reject(error);
        }
      });
      if (input.itemId !== undefined) {
        // Remember that the USER was asked about this item, so its `declined`
        // completion is not mistaken for a CLI-side policy deny — in the
        // bookkeeping of the thread the item is, under the id its rows carry
        // (a collab child's namespaced one). The card itself stays the
        // parent's: no owner, and the provider's own ids in its refs.
        this.requestsOf(input.threadId, true)!.asked.add(this.rowItemId(input.threadId, input.itemId));
      }
      this.emit({
        type: "request.opened",
        payload: {
          requestType,
          // False for every native-callback approval: the provider is blocked
          // waiting on a reply and it must be answered or cancelled (§4.2).
          dismissible: false,
          ...(input.detail !== undefined ? { detail: input.detail } : {}),
          ...(input.reason !== undefined ? { reason: input.reason } : {}),
          ...(input.appName !== undefined ? { appName: input.appName } : {}),
          options: input.options,
          ...(input.args !== undefined ? { args: input.args } : {})
        },
        ...(turnId !== undefined ? { turnId } : {}),
        ...(input.itemId !== undefined ? { itemId: input.itemId } : {}),
        requestId,
        providerRefs: {
          ...(input.turnId !== undefined ? { providerTurnId: input.turnId } : {}),
          ...(input.itemId !== undefined ? { providerItemId: input.itemId } : {}),
          providerRequestId: input.providerRequestId
        },
        raw: input.raw
      });
      // A turn waiting on a human is not a stalled turn (§3.1).
      this.disarmIfIdle();
    });
  }

  // -------------------------------------------------------------------------
  // Settling
  // -------------------------------------------------------------------------

  /**
   * Cancel every open request — the session's own teardown, §4.1 "Settle
   * before interrupt": each card's one `request.resolved` /
   * `user-input.resolved`, marked `withdrawn` (nobody answered it: "Request
   * cancelled" / "Question cancelled", as Claude's, Grok's and OpenCode's
   * teardowns write), and the server's request answered as a cancel. It used
   * to go through `settle`, and read "Approval resolved {cancel}" / "User
   * input submitted" — saying someone answered.
   */
  private settlePendingRequests(): void {
    const approvals = [...this.pendingApprovals.values()];
    this.pendingApprovals.clear();
    for (const approval of approvals) {
      approval.cancel();
    }

    const inputs = [...this.pendingUserInputs.values()];
    this.pendingUserInputs.clear();
    for (const input of inputs) {
      // The card owns the emit (as it does for approvals), so cancelling here
      // does NOT also emit — otherwise every interrupted question produced two
      // `user-input.resolved` rows for one requestId (Q1 finding 17).
      input.cancel();
    }
    // The watchdog was paused while these were open; resume the clock from now
    // rather than from when the cards opened (Q1 finding 16).
    this.noteActivity();
  }

  /**
   * Settle every parked card `match` names that nobody answered, as a Stop
   * settles one — once, on the stamps it was opened with ("Request cancelled"
   * / "Question cancelled": `withdrawn`, ingestion's rule) — but answering
   * nothing on the wire.
   *
   * What ends the wait on a card, and whose cards it reaches:
   *
   * - A turn's end, whatever the status — this thread's own or a collab
   *   child's — for the cards THAT turn raised: the turn that asked is over. A
   *   card asked outside any turn (an MCP elicitation with `turnId: null`) is
   *   not ended by a turn's end.
   * - A thread's close, with or without a turn end — every card of that
   *   thread: a closed thread takes no answer.
   * - `serverRequest/resolved` naming a card — that card, whoever's. A card
   *   still parked cannot be the ack of our own answer: every path that
   *   answers takes the card out before it writes.
   *
   * Left parked, a card paused the watchdog for every later turn, held one of
   * the 32 in-flight slots, kept an approval blocking the composer, and a
   * later Stop answered a request nothing waited on. A child's end is settled
   * before the rows it writes (its call closures, its task row); this
   * thread's own turn end after the turn's end is written, so the host's own
   * dismissal of a stranded question on it (§6.2) is that question's one row
   * — the host writes no second for a closure it wrote itself
   * (`repeatsHostClosure`).
   *
   * Why nothing is written back (fixtures README observation 20 — read, not
   * captured): the installed app-server's binary carries "client request
   * resolved because the turn state was changed", which reads as the server
   * resolving a thread's pending requests itself when that thread's turn ends
   * — though "client request" could also name a client→server request — and
   * fixture 06 shows a `serverRequest/resolved` 1 ms after an interrupted
   * turn's end. In that reading an answer lands on a request the server no
   * longer holds; in the other, the server holds it for a turn or thread that
   * is over and nothing consumes the answer. Dropping it is safe in both;
   * answering is wrong in the first.
   *
   * A card the user answered first is no longer parked, so nothing is settled
   * twice. A message-mode question is never parked here — Codex's async
   * questions are the normaliser's, and a child's message items stay ticks —
   * so §6.2's rule that one may outlive its turn holds by construction.
   */
  private withdrawRequests(reason: string, match: (request: ParkedRequest) => boolean): void {
    let withdrew = false;
    // Approvals, then questions, as `settlePendingRequests` settles them.
    const parked: readonly Map<string, ParkedRequest>[] = [this.pendingApprovals, this.pendingUserInputs];
    for (const requests of parked) {
      for (const [requestId, request] of requests) {
        if (!match(request)) {
          continue;
        }
        requests.delete(requestId);
        request.withdraw(reason);
        withdrew = true;
      }
    }
    if (withdrew) {
      // The watchdog was paused while the cards were open (§3.1); resume it
      // from now, not from when they opened (Q1 finding 16).
      this.noteActivity();
      this.disarmIfIdle();
    }
  }

  /**
   * Fail every parked request outright — used when the transport is gone.
   * Each card writes its own one row (`fail`): `withdrawn`, on the stamps it
   * was opened with. This used to emit "Approval resolved {cancel}" / "User
   * input submitted" itself, on no turn at all.
   */
  private failPendingRequests(reason: string): void {
    const error = new Error(reason);
    const approvals = [...this.pendingApprovals.values()];
    this.pendingApprovals.clear();
    for (const approval of approvals) {
      approval.fail(error);
    }
    const inputs = [...this.pendingUserInputs.values()];
    this.pendingUserInputs.clear();
    for (const input of inputs) {
      input.fail(error);
    }
  }

  /**
   * §3.1, the whole rule in one place: a dead child never leaves a running
   * turn. Every parked request is failed (each card's one `withdrawn` row),
   * the open items close, the turn is settled, every live task is closed
   * `stopped` — and only THEN is `session.exited` emitted.
   */
  private handleExit(reason: ChildExitReason): void {
    if (this.exitHandled) {
      return;
    }
    this.exitHandled = true;
    void this.leftovers?.sweep();
    this.disarmLivenessWatchdog();
    // The child that held the credential is gone (design 2026-10-14 §1.2).
    this.options.sessionTools?.revoke();
    // What the child said before it went is written first, in order: a
    // capture in flight lets go (its call completes without its app) and
    // every frame that waited for it is handled now.
    this.frames.close();

    const outcome = exitOutcome(reason, this.hostInitiatedClose);
    const excerpt = this.stderr.excerpt();

    // 0. Fail every request still parked on the dead transport — each card's
    //    one `withdrawn` row, on its own stamps — and make every later call
    //    fail fast. FIRST, as Claude's, Grok's and OpenCode's teardowns
    //    withdraw theirs before the turn settles: a question on the dying
    //    turn is closed as nobody's answer ("Question cancelled"), not left
    //    for the host's dismissal at that turn's end.
    this.peer?.close(describeExit(reason));
    this.failPendingRequests(`codex exited: ${describeExit(reason)}`);
    // A `/goal` still waiting for its home to settle included: nothing will
    // settle it now.
    this.releaseGoalWaiters(true);

    // 1. Close every item the dead child left `inProgress`. A SIGTERM'd child
    //    writes not one further byte (fixtures README obs. 16), so no
    //    `item/completed` is ever coming and the timeline would keep a command
    //    row spinning for ever (R3 finding 1). Before the turn row, so the
    //    tool never outlives the turn that owns it.
    for (const draft of this.normaliser.closeOpenItems("failed")) {
      this.emit(draft);
    }

    // 2. Settle the in-flight turn: `interrupted` when the stream simply
    //    ended, `failed` with the first captured failure when it ended in
    //    error.
    const turnId = this.activeTurnId;
    if (turnId !== null) {
      const failed = outcome.status === "error";
      this.emit({
        type: "turn.completed",
        payload: {
          state: failed ? "failed" : "interrupted",
          tokenUsage: this.usage.completeTurn(turnId, { interrupted: true }),
          ...(failed
            ? { errorMessage: this.lastError ?? describeExit(reason) }
            : {})
        },
        turnId,
        providerRefs: { providerTurnId: turnId }
      });
      this.activeTurnId = null;
      this.normaliser.noteTurnSettled();
    }
    this.askedItemIds.clear();
    this.fileChangesByItem.clear();
    this.childRequests.clear();
    this.normaliser.forgetAgents();

    // 3. Close every live task; the roster folds `stopped` to `interrupted`.
    for (const task of this.liveTasks.values()) {
      this.emit({
        type: "task.completed",
        payload: {
          taskId: task.taskId,
          status: "stopped",
          ...(task.agentId !== undefined ? { agentId: task.agentId } : {}),
          ...(task.agentPath !== undefined ? { agentPath: task.agentPath } : {})
        },
        ...(task.agentId !== undefined ? { agentId: task.agentId } : {})
      });
    }
    this.liveTasks.clear();

    // 4. Only now the exit itself.
    this.setStatus(outcome.status);
    if (outcome.status === "error") {
      this.lastError = excerpt.length > 0 ? `${outcome.reason}\n${excerpt}` : outcome.reason;
    }
    this.emit({
      type: "session.exited",
      payload: {
        ...(outcome.reason !== undefined ? { reason: outcome.reason } : {}),
        // Recovery is `thread/resume` against the persisted rollout file — the
        // conversation survives the process (fixtures README observation 16).
        recoverable: this.providerThreadId !== null,
        exitKind: outcome.exitKind
      }
    });
    this.options.onClosed();
  }

  // -------------------------------------------------------------------------
  // Liveness watchdog (§3.1)
  // -------------------------------------------------------------------------

  /**
   * The window in force right now: **10 minutes with no activity, widened to
   * 30 while a tool call is open** (§3.1, stated there and nowhere else).
   */
  private livenessWindowMs(): number {
    const windows = TURN_LIVENESS_WINDOWS;
    return this.liveTasks.size > 0 || this.normaliser.openItemIds().length > 0
      ? windows.activeToolMs
      : windows.idleMs;
  }

  /**
   * Arm the watchdog, sleeping on the REMAINING window rather than restarting
   * a timer on every frame — a turn produces hundreds of deltas and a timer
   * per delta is pure churn. Activity only moves `lastActivityAt`; the timer
   * re-arms itself for whatever is left.
   */
  private armLivenessWatchdog(): void {
    this.disarmLivenessWatchdog();
    if (this.activeTurnId === null || this.hasLivenessPause() || this.goalOwnsLiveness()) {
      return;
    }
    const window = this.livenessWindowMs();
    const remaining = Math.max(50, this.lastActivityAt + window - Date.now());
    const timer = setTimeout(() => {
      this.livenessTimer = null;
      // Re-check the pause immediately before cancelling: a turn waiting on a
      // human is not a stalled turn, and a watchdog that ignored that would
      // cancel every request the user left open over lunch (§3.1). A goal
      // that went active while we slept stands this watchdog down too.
      if (this.activeTurnId === null || this.hasLivenessPause() || this.goalOwnsLiveness()) {
        this.armLivenessWatchdog();
        return;
      }
      if (Date.now() - this.lastActivityAt < this.livenessWindowMs()) {
        // Activity landed while we slept, or a tool opened and widened the
        // window. Sleep on the remainder instead of cancelling.
        this.armLivenessWatchdog();
        return;
      }
      const minutes = Math.round(this.livenessWindowMs() / 60_000);
      this.emit({
        type: "runtime.warning",
        payload: { message: `No Codex activity for ${minutes} minutes; stopping the turn.` },
        turnId: this.activeTurnId
      });
      void this.interruptTurn().catch(() => {
        // The interrupt is best effort; the turn is settled either way.
      });
    }, remaining);
    timer.unref?.();
    this.livenessTimer = timer;
  }

  private disarmLivenessWatchdog(): void {
    if (this.livenessTimer !== null) {
      clearTimeout(this.livenessTimer);
      this.livenessTimer = null;
    }
  }

  /** Paused entirely while an approval or user-input request is pending (§3.1). */
  private hasLivenessPause(): boolean {
    return this.pendingApprovals.size > 0 || this.pendingUserInputs.size > 0;
  }

  /**
   * While the thread's goal is active, the HOST's turn watchdog owns its turns
   * — a 60-minute window, and an interrupt that pauses the goal. This one's
   * interrupt pauses nothing, so firing it would only make Codex continue the
   * goal in a new turn: it stands down entirely, and takes the turn back the
   * moment the goal is no longer active (fix round 1, ruling 2).
   */
  private goalOwnsLiveness(): boolean {
    return this.goals.current?.status === "active";
  }

  /**
   * A goal that stopped being active hands a running turn back: arm the
   * watchdog when it is not (the arm itself declines while the goal, or a
   * pending request, still holds it).
   */
  private refreshLivenessWatchdog(): void {
    if (this.activeTurnId !== null && this.livenessTimer === null) {
      this.armLivenessWatchdog();
    }
  }

  private disarmIfIdle(): void {
    if (this.hasLivenessPause()) {
      this.disarmLivenessWatchdog();
      return;
    }
    this.armLivenessWatchdog();
  }

  /**
   * The deadline does not start until the protocol has produced observable
   * progress (§3.1), which is exactly what this stamp records.
   */
  private noteActivity(): void {
    this.lastActivityAt = Date.now();
    if (this.activeTurnId !== null && this.livenessTimer === null) {
      this.armLivenessWatchdog();
    }
  }

  // -------------------------------------------------------------------------
  // Plumbing
  // -------------------------------------------------------------------------

  private surfaceStderr(lines: ReturnType<StderrCapture["push"]>): void {
    for (const line of lines) {
      if (line.class === "drop") {
        continue;
      }
      if (line.class === "error") {
        this.emit({
          type: "runtime.error",
          payload: { message: line.text, class: "provider_error" }
        });
      } else {
        this.emit({ type: "runtime.warning", payload: { message: line.text } });
      }
    }
  }

  private watchStderr(child: ProviderChild): void {
    child.stderr.on("data", (chunk: Buffer) => {
      this.surfaceStderr(this.stderr.push(chunk));
    });
    child.stderr.on("end", () => {
      this.surfaceStderr(this.stderr.flush());
    });
  }

  /**
   * Emit `thread.started` exactly once per provider thread.
   *
   * `thread/start` answers the id AND fires a `thread/started` notification,
   * while `thread/resume` answers the id and fires nothing (it sends
   * `thread/goal/cleared` instead). Announcing from the response covers both,
   * and this guard is what stops the `thread/start` path emitting twice.
   */
  private announceThread(providerThreadId: string): void {
    if (this.announcedThreadId === providerThreadId) {
      return;
    }
    this.announcedThreadId = providerThreadId;
    this.emit({ type: "thread.started", payload: { providerThreadId } });
  }

  private emit(draft: RuntimeEventDraft): void {
    this.updatedAt = this.options.context.clock.nowIso();
    this.options.emit(draft);
  }

  private setStatus(status: ProviderSessionStatus): void {
    if (this.status === status) {
      return;
    }
    this.status = status;
    this.emit({
      type: "session.state.changed",
      payload: {
        state: status,
        ...(this.lastError !== undefined && status === "error" ? { reason: this.lastError } : {})
      }
    });
  }

  /**
   * A policy/hook deny with no user approval behind it (§4.2 `tool.denied`).
   *
   * Codex has no dedicated signal for one: a command or patch the CLI refuses
   * on its own completes as an ordinary item with `status: "declined"` —
   * exactly like one the user declined. The only thing that tells them apart
   * is whether we ever opened a request for that item id, so the timeline can
   * render a CLI denial AS a denial even though no `request.*` event exists.
   */
  private toolDeniedFor(draft: RuntimeEventDraft): RuntimeEventDraft | null {
    if (draft.type !== "item.completed" || draft.payload.status !== "declined") {
      return null;
    }
    const itemId = draft.itemId;
    // A collab child's call was asked about in the child's own bookkeeping.
    if (itemId === undefined || this.requestsOf(draft.agentId, false)?.asked.delete(itemId) === true) {
      return null;
    }
    return {
      type: "tool.denied",
      payload: {
        toolName: draft.payload.title ?? draft.payload.itemType,
        toolUseId: itemId,
        reason: "Denied by Codex's own policy; you were not asked.",
        // A collab child's call: the deny is a row of the child's, as the call is.
        ...(draft.agentId !== undefined ? { agentId: draft.agentId } : {})
      },
      ...(draft.turnId !== undefined ? { turnId: draft.turnId } : {}),
      itemId,
      ...(draft.agentId !== undefined ? { agentId: draft.agentId } : {}),
      ...(draft.providerRefs !== undefined ? { providerRefs: draft.providerRefs } : {})
    };
  }

  /**
   * Remember a `fileChange` item's declared changes so the approval that
   * follows can be joined to them by `itemId` (E2E E7).
   *
   * Bounded by construction: an entry is dropped the moment its approval is
   * answered or its item completes — an approval always comes before the end
   * it decides (fixture `04-…`) — and the whole map goes when its turn ends:
   * this thread's own settling turn for its items; for a collab child's, which
   * sit in the child's own bookkeeping (a child's `agentId` is its thread id),
   * the child's own turn end, its thread's close, a Stop or the exit.
   */
  private rememberFileChange(draft: RuntimeEventDraft): void {
    if (draft.type !== "item.started" && draft.type !== "item.completed") {
      return;
    }
    if (draft.payload.itemType !== "file_change" || draft.itemId === undefined) {
      return;
    }
    if (draft.type === "item.completed") {
      this.requestsOf(draft.agentId, false)?.fileChanges.delete(draft.itemId);
      return;
    }
    const changes = (draft.payload.data as { changes?: unknown } | undefined)?.changes;
    if (Array.isArray(changes) && changes.length > 0) {
      this.requestsOf(draft.agentId, true)!.fileChanges.set(
        draft.itemId,
        changes as CodexProtocol.v2.FileUpdateChange[]
      );
    }
  }

  /** A request or row about a collab child's thread, never this one's. */
  private isChildThread(threadId: string | undefined): threadId is string {
    return threadId !== undefined && this.providerThreadId !== null && threadId !== this.providerThreadId;
  }

  /**
   * The id an item's rows carry: the provider's own for this thread's items, a
   * collab child's namespaced by its thread (`childItemId`, as the normaliser
   * names the child's rows). A request names the provider's ids, so the
   * bookkeeping that joins a request to its item goes through here.
   */
  private rowItemId(threadId: string | undefined, itemId: string): string {
    return this.isChildThread(threadId) ? childItemId(threadId, itemId) : itemId;
  }

  /**
   * The request bookkeeping of `threadId`'s items: this thread's own, or a
   * collab child's (`create` makes a child's on first use). Kept apart so the
   * parent's settling turn never clears what a child's card still needs.
   */
  private requestsOf(threadId: string | undefined, create: boolean): RequestBookkeeping | undefined {
    if (!this.isChildThread(threadId)) {
      return { asked: this.askedItemIds, fileChanges: this.fileChangesByItem };
    }
    let requests = this.childRequests.get(threadId);
    if (requests === undefined && create) {
      requests = { asked: new Set(), fileChanges: new Map() };
      this.childRequests.set(threadId, requests);
    }
    return requests;
  }

  /**
   * The turn an APPROVAL's rows ride: its own for this thread's requests; for
   * a collab child's, the PARENT turn live as it arrives, or none between
   * parent turns — as the child's call rides the parent turn it started in
   * (`normalise.ts` `childCallEnvelope`). Stamped with the child's own turn,
   * a turn this thread never had, `read_transcript` placed the card in no turn
   * and any rewind dropped it (`reduceReverted` keeps a row only on a kept turn
   * or on none). Safe on the parent's turn because nothing settles an approval
   * by the turn it is stamped with: the fold derives pending approvals without
   * one (`pending.ts`), only a Stop, the exit or a host's first load closes
   * them on the host, and the adapter ends a card with the turn that RAISED
   * it — the child's own, for a child's card — or its thread's close, or the
   * server's resolution, always with this same stamp
   * ({@link withdrawRequests}). The card stays the parent's (no owner); the
   * provider's turn stays in its refs. A QUESTION is different —
   * {@link questionTurnId}.
   */
  private requestTurnId(threadId: string | undefined, providerTurnId: string | undefined): string | undefined {
    return this.isChildThread(threadId) ? (this.activeTurnId ?? undefined) : providerTurnId;
  }

  /**
   * The turn a QUESTION's rows ride: its own for this thread's questions;
   * NONE for a collab child's. Unlike an approval, a question is settled by
   * its turn: when a turn ends, the host dismisses every native-callback
   * question on it (`settleStrandedQuestions` in the orchestrator, §6.2 — the
   * provider's request died with the turn, and the card must not block the
   * composer), in the log only, never answering the adapter. A child's
   * request does not die with the PARENT's turn: a parent whose `wait`
   * returned settles its turn while the child's card is still open, and on the
   * parent's turn that sweep took the card away while the child stayed blocked
   * on `item/tool/requestUserInput` until a Stop. The child's own turn is no
   * answer either — a turn this thread never had, which every rewind drops.
   * Turnless, the card is answered or cancelled like any other, and a Stop,
   * the exit, a host's first load or the end of the child's own wait
   * ({@link withdrawRequests}) settles it; the provider's turn stays in its
   * refs.
   */
  private questionTurnId(threadId: string | undefined, providerTurnId: string): string | undefined {
    return this.isChildThread(threadId) ? undefined : providerTurnId;
  }

  /** Keep the live-task registry in step with what the normaliser emitted. */
  private trackTask(draft: RuntimeEventDraft): void {
    if (draft.type === "task.started") {
      this.liveTasks.set(draft.payload.taskId, {
        taskId: draft.payload.taskId,
        ...(draft.payload.agentId !== undefined ? { agentId: draft.payload.agentId } : {}),
        ...(draft.payload.agentPath !== undefined ? { agentPath: draft.payload.agentPath } : {})
      });
    } else if (draft.type === "task.completed") {
      this.liveTasks.delete(draft.payload.taskId);
    }
  }

  /**
   * A request id unique across every session this THREAD ever had (R2-1).
   *
   * The epoch is what carries that: the counter alone restarts at 1 with each
   * new provider session, and the host's resolved-request tombstones outlive
   * the session.
   */
  private nextRequestId(): string {
    this.requestSeq += 1;
    return `codex-${this.threadId}-${this.requestEpoch}-${this.requestSeq}`;
  }

  // -------------------------------------------------------------------------
  // MCP Apps (spec 2026-10-14 §3): an app's requests, through Codex's own MCP
  // client — any server the user configured works without Orquester
  // connecting to it, under the thread's own credentials.
  // -------------------------------------------------------------------------

  /** The server's tools as this session's MCP client lists them. */
  async mcpListTools(server: string): Promise<AdapterMcpTool[]> {
    // `tool-info` then `call-tool` list the same server back to back.
    const cached = this.appTools.get(server);
    if (cached !== undefined) {
      return cached;
    }
    const tools = await this.listServerTools(server);
    this.appTools.set(server, tools);
    return tools;
  }

  private async listServerTools(server: string): Promise<AdapterMcpTool[]> {
    const peer = this.requirePeer();
    const threadId = this.requireProviderThreadId();
    let cursor: string | null = null;
    // Paged: a host with many servers answers in pages; bounded all the same.
    for (let page = 0; page < MCP_STATUS_MAX_PAGES; page += 1) {
      const response: CodexProtocol.v2.ListMcpServerStatusResponse = await this.bounded(
        () =>
          peer.request("mcpServerStatus/list", {
            threadId,
            detail: "toolsAndAuthOnly",
            ...(cursor !== null ? { cursor } : {})
          }),
        AGENT_HOST_DEADLINES.probeMs,
        "mcpServerStatus/list"
      );
      const entry = response.data.find((candidate) => candidate.name === server);
      if (entry !== undefined) {
        return Object.values(entry.tools).flatMap((tool) => (tool === undefined ? [] : [adapterMcpTool(tool)]));
      }
      cursor = response.nextCursor;
      if (cursor === null) {
        break;
      }
    }
    return [];
  }

  async mcpCallTool(input: {
    server: string;
    tool: string;
    arguments: Record<string, unknown>;
  }): Promise<McpAppCallToolResult> {
    const peer = this.requirePeer();
    const threadId = this.requireProviderThreadId();
    const response = await this.bounded(
      () =>
        peer.request("mcpServer/tool/call", {
          threadId,
          server: input.server,
          tool: input.tool,
          arguments: input.arguments as CodexProtocol.v2.McpServerToolCallParams["arguments"]
        }),
      MCP_APP_REQUEST_MS,
      "mcpServer/tool/call"
    );
    return normalizeMcpAppToolResult(response);
  }

  async mcpReadResource(input: { server: string; uri: string }): Promise<{ contents: unknown[] }> {
    const peer = this.requirePeer();
    const threadId = this.requireProviderThreadId();
    const response = await this.bounded(
      () => peer.request("mcpServer/resource/read", { threadId, server: input.server, uri: input.uri }),
      MCP_APP_REQUEST_MS,
      "mcpServer/resource/read"
    );
    return { contents: response.contents };
  }

  /** The apps' context for `turn/start`, as untrusted entries; undefined when none. */
  private additionalAppContext(): CodexProtocol.v2.TurnStartParams["additionalContext"] {
    const entries = this.options.appContext?.();
    if (entries === undefined || entries.size === 0) {
      return undefined;
    }
    const context: Record<string, CodexProtocol.v2.AdditionalContextEntry> = {};
    for (const [key, value] of entries) {
      context[key] = { kind: "untrusted", value };
    }
    return context;
  }

  private requirePeer(): CodexPeer {
    const peer = this.peer;
    if (peer === null || peer.isClosed) {
      throw new Error(`codex session for thread ${this.threadId} is not connected`);
    }
    return peer;
  }

  private requireProviderThreadId(): string {
    const id = this.providerThreadId;
    if (id === null) {
      throw new Error(`codex session for thread ${this.threadId} has no provider thread`);
    }
    return id;
  }

  /** Timeouts kill the child so an expired operation cannot leave a session starting. */
  private bounded<T>(work: () => Promise<T>, timeoutMs: number, label: string): Promise<T> {
    return withDeadline(work, {
      label: `codex ${label}`,
      timeoutMs,
      onTimeout: () => {
        this.lastError = `codex ${label} timed out after ${timeoutMs}ms`;
        void this.child?.kill();
      },
      signal: this.options.context.signal
    });
  }
}

const HOST_CLIENT_VERSION = "1";

/**
 * Goals §6.2.3: a provider refusal reads in the provider's own words — "cannot
 * update goal for thread …: no goal exists", "goals feature is disabled" — not
 * behind our `thread/goal/set failed:` prefix, and a JSON-string message is
 * unwrapped (fixtures README obs. 13). Anything else — a deadline, a closed
 * transport — is already worded by us.
 */
function goalCommandError(error: unknown): Error {
  if (error instanceof CodexRpcError) {
    return new Error(presentableError(error.providerMessage));
  }
  return error instanceof Error ? error : new Error(String(error));
}

/**
 * One deadline shared by every step of one goal operation — a `/goal`
 * command, a pause, a carry — on the wall clock the timers run on.
 */
interface GoalBudget {
  /** What an expiry names: the whole operation, not the request that ran out. */
  readonly label: string;
  readonly totalMs: number;
  remaining(): number;
}

function goalBudget(label: string, totalMs: number): GoalBudget {
  const deadlineAt = Date.now() + totalMs;
  return { label, totalMs, remaining: () => deadlineAt - Date.now() };
}

/**
 * Codex refusing a goal update because the thread has no goal. Its message is
 * the only thing that tells this refusal apart — every refusal is `-32600`
 * (fixtures README observations 13 and 23).
 */
function isNoGoalRefusal(error: unknown): boolean {
  return error instanceof CodexRpcError && /\bno goal exists\b/i.test(error.providerMessage);
}

/** A selection's option value, when it names a non-empty string. */
function selectedOptionOf(selection: ModelSelection, id: string): string | undefined {
  const option = selection.options?.find((entry) => entry.id === id);
  if (option === undefined || typeof option.value !== "string" || option.value.length === 0) {
    return undefined;
  }
  return option.value;
}

/** The same model, effort and service tier: what a turn would send Codex. */
function sameTurnSettings(a: ModelSelection, b: ModelSelection): boolean {
  return (
    a.model === b.model &&
    selectedOptionOf(a, "effort") === selectedOptionOf(b, "effort") &&
    selectedOptionOf(a, "serviceTier") === selectedOptionOf(b, "serviceTier")
  );
}

/**
 * `thread/turns/list` paging: 50 turns a page, 20 pages at most — a thousand
 * turns, which bounds even a rewind's lookup of a turn it never finds.
 */
const TURNS_PAGE_SIZE = 50;
const MAX_TURN_PAGES = 20;

// ---------------------------------------------------------------------------
// Question filtering (§4.5 "Two question paths")
// ---------------------------------------------------------------------------

/**
 * The RPC path's filter.
 *
 * §4.5 describes T3's filter as keying on `prompt` and requiring "at least one
 * option whose label *and* description are both non-empty". On 0.154.0:
 *
 * - the prompt field is **`question`** — a filter keyed on `prompt` drops every
 *   question;
 * - `options` is `Array<{label, description}> | null`, with **no `value`**, so
 *   §4.1's `value` is always undefined for Codex and the answer must be the
 *   *label*;
 * - `isOther` maps onto `allowCustomAnswer`, and an `isOther` question with no
 *   options is a legitimate free-text-only question, so **"at least one
 *   option" is not required when `isOther` is set**;
 * - `multiSelect` does not exist on the wire, and `answers` is an array anyway,
 *   so T3's hard-coded `false` is still right.
 *
 * (fixtures README observation 11.)
 */
// ---------------------------------------------------------------------------
// File-change approvals (E2E E7)
// ---------------------------------------------------------------------------

/** How many added/removed lines a unified diff hunk declares. */
function countDiffLines(diff: string): { added: number; removed: number } {
  let added = 0;
  let removed = 0;
  for (const line of diff.split("\n")) {
    if (line.startsWith("+++") || line.startsWith("---")) {
      continue;
    }
    if (line.startsWith("+")) {
      added += 1;
    } else if (line.startsWith("-")) {
      removed += 1;
    }
  }
  return { added, removed };
}

/**
 * The approval card's body: the path(s) and the size of the change, joined
 * from the `fileChange` item because the request itself carries neither
 * (fixtures README obs. 2; E2E E7).
 *
 * The full diff rides `args.changes`; this is the one-line summary, so a card
 * with no room for a diff still names the file rather than its own type.
 */
function fileChangeDetail(
  changes: readonly CodexProtocol.v2.FileUpdateChange[],
  reason?: string
): string {
  if (changes.length === 0) {
    // The join found nothing — say so plainly rather than inventing a path.
    return reason ?? "Apply a file change (the provider sent no file list).";
  }
  const parts = changes.map((change) => {
    const { added, removed } = countDiffLines(change.diff);
    const counts = added > 0 || removed > 0 ? ` +${added} −${removed}` : "";
    return `${change.path}${counts}`;
  });
  const summary = parts.join("\n");
  return reason !== undefined && reason.length > 0 ? `${reason}\n${summary}` : summary;
}

// ---------------------------------------------------------------------------
// MCP elicitation (§4.5 the five handlers; R3 finding 11)
// ---------------------------------------------------------------------------

interface ElicitationShape {
  /**
   * True when this elicitation is an **approval** rather than a real MCP form.
   *
   * `mode: "form"` is used for both. `_meta.codex_approval_kind` is what tells
   * them apart (fixtures README obs. 12); an empty `requestedSchema.properties`
   * is the corroborating signal, since an approval asks for no fields. Only the
   * approval flavour can be answered by an Approve/Decline card — answering a
   * genuine form that way would accept it with `content: null`, handing the MCP
   * server none of the fields it asked for.
   */
  isApproval: boolean;
  /** The option set, narrowed by `_meta.persist` when the server states it. */
  options: ApprovalOption[];
}

function describeElicitation(
  params: CodexProtocol.v2.McpServerElicitationRequestParams
): ElicitationShape {
  const meta = readMetaRecord(params);
  const approvalKind = meta === null ? undefined : meta.codex_approval_kind;
  const hasApprovalKind = typeof approvalKind === "string" && approvalKind.length > 0;
  const schemaIsEmpty = requestedSchemaIsEmpty(params);

  const persist = meta === null ? undefined : meta.persist;
  const scopes = Array.isArray(persist)
    ? persist.filter((entry): entry is string => typeof entry === "string")
    : null;

  // Absent `persist` means the server did not say; offer the default four.
  // Present means it enumerated what it accepts, so drop what it did not.
  const options =
    scopes === null
      ? [...DEFAULT_APPROVAL_OPTIONS]
      : DEFAULT_APPROVAL_OPTIONS.filter((option) => {
          if (option.decision === "acceptForSession") {
            return scopes.includes("session");
          }
          if (option.decision === "acceptAlways") {
            return scopes.includes("always");
          }
          // Cancel, Decline and a one-shot Approve are always available.
          return true;
        });

  return {
    isApproval: hasApprovalKind || schemaIsEmpty,
    options: options.length > 0 ? options : [...DEFAULT_APPROVAL_OPTIONS]
  };
}

function readMetaRecord(
  params: CodexProtocol.v2.McpServerElicitationRequestParams
): Record<string, unknown> | null {
  const meta = (params as { _meta?: unknown })._meta;
  if (typeof meta !== "object" || meta === null || Array.isArray(meta)) {
    return null;
  }
  return meta as Record<string, unknown>;
}

function requestedSchemaIsEmpty(
  params: CodexProtocol.v2.McpServerElicitationRequestParams
): boolean {
  const schema = (params as { requestedSchema?: unknown }).requestedSchema;
  if (typeof schema !== "object" || schema === null) {
    return true;
  }
  const properties = (schema as { properties?: unknown }).properties;
  if (typeof properties !== "object" || properties === null) {
    return true;
  }
  return Object.keys(properties).length === 0;
}

function toUserInputQuestions(
  questions: readonly CodexProtocol.v2.ToolRequestUserInputQuestion[]
): UserInputQuestion[] {
  const out: UserInputQuestion[] = [];
  for (const question of questions) {
    const id = question.id.trim();
    const header = question.header.trim();
    const prompt = question.question.trim();
    if (id.length === 0 || header.length === 0 || prompt.length === 0) {
      continue;
    }
    const options = (question.options ?? [])
      .map((option) => ({ label: option.label.trim(), description: option.description.trim() }))
      .filter((option) => option.label.length > 0 && option.description.length > 0);
    if (options.length === 0 && !question.isOther) {
      continue;
    }
    out.push({
      id,
      header,
      question: prompt,
      options,
      // `isOther` is carried through in the provider's own spelling as well as
      // the canonical `allowCustomAnswer`, so the composer can render Codex's
      // free-text affordance exactly (W13's request).
      ...(question.isOther ? { allowCustomAnswer: true, isOther: true } : {}),
      // A secret answer is masked by the composer and never reaches a draft.
      ...(question.isSecret ? { isSecret: true } : {}),
      multiSelect: false
    });
  }
  return out;
}

/**
 * `{answers: {<questionId>: {answers: [<label>]}}}` — exactly T3's shape, and
 * accepted by the server verbatim. A question the user did not answer is
 * omitted rather than sent empty.
 */
function toCodexAnswers(
  questions: readonly Pick<UserInputQuestion, "id">[],
  answers: Record<string, unknown>
): Record<string, CodexProtocol.v2.ToolRequestUserInputAnswer> {
  const out: Record<string, CodexProtocol.v2.ToolRequestUserInputAnswer> = {};
  for (const question of questions) {
    const value = answers[question.id];
    const list = normaliseAnswer(value);
    if (list.length === 0) {
      continue;
    }
    out[question.id] = { answers: list };
  }
  return out;
}

function normaliseAnswer(value: unknown): string[] {
  if (typeof value === "string") {
    return value.length > 0 ? [value] : [];
  }
  if (Array.isArray(value)) {
    return value.filter((entry): entry is string => typeof entry === "string" && entry.length > 0);
  }
  return [];
}

/** Pages of `mcpServerStatus/list` read looking for one server. */
const MCP_STATUS_MAX_PAGES = 10;
/** An app's tool call or resource read: as long as a tool may take, never unbounded. */
const MCP_APP_REQUEST_MS = 120_000;

/**
 * The completion of call `itemId` with its app: the reference goes on the
 * row's data (`data.mcpApp`, which `slim.ts` and the timeline read). Any
 * other draft passes through.
 */
function withMcpApp(itemId: string, mcpApp: McpAppReference): (draft: RuntimeEventDraft) => RuntimeEventDraft {
  return (draft) => {
    if (draft.type !== "item.completed" || draft.itemId !== itemId || draft.payload.itemType !== "mcp_tool_call") {
      return draft;
    }
    const data = (draft.payload.data ?? {}) as Record<string, unknown>;
    return { ...draft, payload: { ...draft.payload, data: { ...data, mcpApp } } };
  };
}

/** A Codex `Tool` as the host's MCP Apps checks read it. */
function adapterMcpTool(tool: CodexProtocol.Tool): AdapterMcpTool {
  const annotations =
    tool.annotations !== null && typeof tool.annotations === "object" && !Array.isArray(tool.annotations)
      ? (tool.annotations as Record<string, unknown>)
      : {};
  const title = typeof tool.title === "string" ? tool.title : typeof annotations.title === "string" ? annotations.title : undefined;
  return {
    name: tool.name,
    ...(title !== undefined ? { title } : {}),
    readOnly: annotations.readOnlyHint === true,
    ...(tool._meta !== undefined ? { meta: tool._meta } : {}),
    definition: tool
  };
}
