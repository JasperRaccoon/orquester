/**
 * Agent host — the Grok adapter (spec §4.5 Grok).
 *
 * Ported from T3 Code (MIT):
 * `apps/server/src/provider/Layers/GrokAdapter.ts` +
 * `apps/server/src/provider/Layers/GrokProvider.ts`.
 *
 * One `grok agent stdio` child **per thread**, speaking ACP plus the `x.ai/*`
 * extensions in both spellings. The generic transport lives in `acp/`; the
 * per-thread machinery in `session.ts`; the frame→event translation in
 * `normalize.ts`, the modules it routes to (`segments.ts`, `tool-calls.ts`,
 * `subagents.ts`, `background-tasks.ts`, `loops.ts`) and the state they
 * share (`normalizer-state.ts`), with the session's goal mirrored by
 * `goal.ts`; the probe in `probe.ts`.
 *
 * Where this adapter deviates from spec §4.5, it is because the CLI installed
 * on this host behaves differently and the fixtures prove it. Each deviation
 * is documented at its call site; the headline ones are:
 *
 * - **Grok DOES emit token usage and a context window**, so
 *   `reportsContextWindow` is `true` and `turn.completed` carries a real
 *   `TurnTokenUsage` (§4.5 says it emits none).
 * - **Permission requests are off unless `[features] support_permission =
 *   true`** — the adapter writes that key into a managed account home, or
 *   warns when the home is not ours to edit.
 * - **`allow_always` is advertised**, as `options[0]`; selection keys on
 *   `kind`, never on index.
 * - **`session/load` replay arrives as `_x.ai/session/update`**, a method name
 *   T3 does not register.
 * - **Plan mode is declared** via `_meta["x.ai/tool"].kind`, not inferred.
 * - **Concurrent prompts are queued, not steered**, so steering is implemented
 *   as cancel-then-send under the same turn id.
 */

import type {
  AccountHome,
  AdapterCapabilities,
  AgentAdapterId,
  ApprovalDecision,
  ProviderSession,
  ProviderSnapshot,
  RuntimeEvent,
  Skill,
  ThreadSnapshot,
  WorkspaceSnapshot
} from "@orquester/api/agent-chat";

import {
  McpAppSessionUnavailableError,
  type AdapterContext,
  type AdapterFactory,
  type AdapterMcpApps,
  type AgentAdapter,
  type ApprovalResponseOptions,
  type RollbackTarget,
  type SendTurnInput,
  type SendTurnResult,
  type SessionCatalog,
  type StartSessionInput
} from "../../adapter.ts";
import { join } from "node:path";

import { MAX_TURN_INPUT_CHARS } from "@orquester/api/agent-chat";
import { projectGrokHistory } from "./history.ts";
import { GROK_EXTRA_ENV, grokAutoCompactPercent } from "./launch.ts";
import { prepareGrokProfileSpawn, type GrokProfileSpawn } from "./profile-launch.ts";
import { planAttachments } from "../attachment-lines.ts";
import { pendingStatusMessage } from "../pending.ts";
import {
  COMPACT_SLASH_COMMAND,
  FALLBACK_GROK_MODELS,
  parseGrokInspectSkills,
  probeGrok,
  probeSkills
} from "./probe.ts";
// boxes:
import { runInBox } from "../../boxes/box-tools.ts";
import type { BoxLaunch } from "../../boxes/index.ts";
import { AGENT_HOST_DEADLINES } from "../../support/deadline.ts";
import { issueSessionToolsGrant, launchHomeKey } from "../../session-tools/index.ts";
import { GrokSession } from "./session.ts";
// boxes:
import { boxGrokPluginNames, grokBoxMcpServers, launchGrokInBox, type GrokBoxLaunch } from "./box-launch.ts";
import { ACCOUNT_HOME_ENV_VAR } from "../../support/env.ts";
import { McpAppSnapshotStore } from "../mcp-app-capture.ts";
import { recordLeftoverWork, sweepLeftoverWork } from "../../support/leftover-work.ts";

/** The registry ids this adapter serves. */
const GROK_REF_IDS = ["grok"] as const;
const ADAPTER_ID: AgentAdapterId = "grok";

/**
 * §4.1 capabilities.
 *
 * `reportsContextWindow: true` is the reality correction of §4.5: the context
 * size rides `_meta.totalTokens` on every streamed chunk and the window is
 * `initialize._meta.modelState…totalContextTokens` (500 000).
 *
 * `showPlanModeToggle: false` stays — plan mode is entered by the *model*
 * through `enter_plan_mode`, not by a per-turn client flag, so a toggle would
 * promise a control that does not exist.
 *
 * `supportsConversationRollback: false` stays too: there is no provider-side
 * rollback, and §5.5 step 2 refuses before anything is touched.
 *
 * `goals` (goals §4.5): `/goal …` is forwarded and the CLI parses it; the goal
 * runs inside the prompt that set it (fixture 30), and the CLI never continues
 * a goal across turns by itself (`continuesAcrossTurns: false`) — the prompts
 * it starts on its own (fixtures README observation 40) are turns of their
 * own; and `/goal status|pause|resume|clear` are prompts like any other.
 * Grok would queue a second prompt behind the running one (fixtures README
 * observation 19), but a steer cancels the running prompt first — the whole
 * goal run, which Grok then reports paused (read off 1.0.3, not captured) —
 * so the chip offers only resume and clear, and nothing while a turn runs.
 */
const GROK_CAPABILITIES: AdapterCapabilities = {
  sessionModelSwitch: "in-session",
  supportsConversationRollback: false,
  showPlanModeToggle: false,
  reportsContextWindow: true,
  compaction: { type: "slash-command", command: "/compact" },
  // `subagent-completed-<id>` / `task-completed-<id>`: the CLI prompts the
  // parent itself when background work ends (`openWakeTurn`).
  wakesOnBackgroundCompletion: true,
  // Its shells and monitors run in sessions of their own: a deploy, a restart or a crash leaves
  // them running (`stopBackgroundTasks`' `leftRunning`); only the user's end sweeps them.
  backgroundShellsOutliveSession: true,
  goals: { command: "provider", actions: ["resume", "clear"], continuesAcrossTurns: false }
};

/**
 * The §3.2 PENDING snapshot: what `GET /providers` answers for Grok before any
 * probe has run in this host process. Synchronous, no I/O.
 *
 * *T3: `apps/server/src/provider/makeManagedServerProvider.ts:69-73` —
 * `initialSnapshot(settings)`; `Layers/ClaudeProvider.ts:595-640` — the pending
 * shape (`installed:false`, `auth:{status:"unknown"}`, the "has not been
 * checked in this session yet" message) **plus a bundled catalog**.
 *
 * `status` is `"unknown"`, never `"error"`: an unlooked-at provider must not
 * raise the client's "sign in again" toast (`adapters/pending.ts`).
 */
export function pendingGrokSnapshot(checkedAt: string): ProviderSnapshot {
  return {
    id: ADAPTER_ID,
    refIds: [...GROK_REF_IDS],
    installed: false,
    version: null,
    status: "unknown",
    message: pendingStatusMessage("Grok"),
    auth: { status: "unknown" },
    checkedAt,
    models: [...FALLBACK_GROK_MODELS],
    slashCommands: [COMPACT_SLASH_COMMAND],
    skills: [],
    capabilities: GROK_CAPABILITIES
  };
}

/** At most this many per-cwd overlays are retained (§4.6.4). */
const MAX_WORKSPACE_SNAPSHOTS = 16;

/**
 * The home a probe uses before any session has named one. An EMPTY path is
 * deliberate: `support/env.ts` only sets `GROK_HOME` for a non-empty path, so
 * this means "the CLI's own identity" rather than "an empty directory that
 * looks logged out".
 */
const PROBE_SYSTEM_HOME: AccountHome = { kind: "system", path: "" };

class GrokAdapter implements AgentAdapter {
  readonly id = ADAPTER_ID;
  readonly capabilities = GROK_CAPABILITIES;

  /** §3.2 layer one. Synchronous, no I/O — see `adapters/pending.ts`. */
  pendingSnapshot(checkedAt: string): ProviderSnapshot {
    return pendingGrokSnapshot(checkedAt);
  }

  private readonly context: AdapterContext;
  private readonly sessions = new Map<string, GrokSession>();
  /** {@link sessionCatalog}'s skills, read once per live session. */
  private readonly sessionSkills = new WeakMap<GrokSession, Promise<Skill[]>>();
  /** Every session's stored MCP App snapshots, so an unchanged document is stored once per thread. */
  private readonly mcpAppSnapshots = new McpAppSnapshotStore();
  /**
   * The leftover sweeps of sessions that already left the map — a CLI that
   * exited on its own — so the host's teardown still waits for them
   * (`GrokSession.stopLeftovers`).
   */
  private readonly sweeps = new Set<Promise<void>>();
  /**
   * Every session stop in flight — a restart's, a replaced session's, the
   * host's teardown's — so {@link stopAll} waits for all of them, not only
   * for the ones its own call started. The host's teardown calls it twice:
   * this adapter's abort listener takes the session map and starts every
   * stop, and `main.ts`'s own call, right after, used to find the map empty
   * and return at once — the process then exited with the helper sweep and
   * the closing rows still in flight (final review A, I1).
   */
  private readonly stopping = new Set<Promise<void>>();
  private readonly queue: RuntimeEvent[] = [];
  private waiter: ((value: void) => void) | null = null;
  private closed = false;
  private readonly workspaceSnapshots = new Map<string, WorkspaceSnapshot>();
  private lastSnapshot: ProviderSnapshot | null = null;
  private refreshInFlight: Promise<ProviderSnapshot> | null = null;
  /**
   * The last account home a session was started under, so the probe reads the
   * identity the user actually selected. Without it `grok models` runs against
   * whatever `~/.grok` the daemon user has — which on a managed deployment is
   * nothing, and the snapshot then reports `unauthenticated` for an account
   * that works perfectly (observed on the first smoke run).
   */
  private probeHome: AccountHome = PROBE_SYSTEM_HOME;

  constructor(context: AdapterContext) {
    this.context = context;
    context.signal.addEventListener(
      "abort",
      () => {
        // `stopAll` awaits every `session.stop()`, any of which can reject;
        // `main.ts` wraps its own call for exactly this reason and the signal
        // handler must too (Q1 #26). `.finally` would re-throw.
        void this.stopAll()
          .catch((error: unknown) => {
            this.context.logger.warn("grok: stopAll failed during shutdown", error);
          })
          .then(() => {
            this.closeStream();
          });
      },
      { once: true }
    );
  }

  // ------------------------------------------------------------ the stream

  get events(): AsyncIterable<RuntimeEvent> {
    return {
      [Symbol.asyncIterator]: (): AsyncIterator<RuntimeEvent> => ({
        next: async (): Promise<IteratorResult<RuntimeEvent>> => {
          for (;;) {
            const next = this.queue.shift();
            if (next !== undefined) {
              return { value: next, done: false };
            }
            if (this.closed) {
              return { value: undefined, done: true };
            }
            await new Promise<void>((resolve) => {
              this.waiter = resolve;
            });
          }
        }
      })
    };
  }

  private emit = (event: RuntimeEvent): void => {
    this.queue.push(event);
    this.wake();
  };

  private wake(): void {
    const waiter = this.waiter;
    if (waiter !== null) {
      this.waiter = null;
      waiter();
    }
  }

  /**
   * End the event stream. Only the host shutting down does this: `stopAll()`
   * alone must NOT, or a host that stops every session and then starts a new
   * one would find its consumer already finished.
   */
  private closeStream(): void {
    this.closed = true;
    this.wake();
  }

  // ----------------------------------------------------------- lifecycle

  async startSession(input: StartSessionInput): Promise<ProviderSession> {
    const existing = this.sessions.get(input.threadId);
    if (existing !== undefined) {
      // One live session per thread: a cursor must never be advanced by two
      // processes (§3.1).
      await this.track(existing.stop());
      this.sessions.delete(input.threadId);
    }

    const hostCommand = await this.context.resolveBin("grok");
    if (hostCommand === null && input.box === undefined) {
      throw new Error("Grok CLI (`grok`) is not installed or not on PATH.");
    }

    const env = this.context.buildEnv({
      threadId: input.threadId,
      home: input.home,
      extraEnv: GROK_EXTRA_ENV
    });

    // Agent Profiles (spec §6.3): a profile thread renders its home's `config.toml` and gets
    // `--no-leader` / `--plugin-dir` before every spawn; a home it cannot launch from fails the
    // start (`profile-launch.ts`). `null` for a Global thread — nothing below changes for it.
    // boxes (spec 2026-10-19 §8.5): sync, then the box's grok. A profile's home is rendered on
    // this machine (the source its box copy syncs from) with the plugins `grok inspect` finds IN
    // the box, then synced into the box again.
    let profileSpawn: GrokProfileSpawn | null;
    let boxLaunch: BoxLaunch | undefined;
    if (input.box === undefined) {
      profileSpawn = await prepareGrokProfileSpawn({ profile: input.profile, env, command: hostCommand! });
    } else {
      boxLaunch = await launchGrokInBox(this.context, { ...input, box: input.box }, env[ACCOUNT_HOME_ENV_VAR.grok] ?? input.home.path);
      try {
        profileSpawn = await prepareGrokProfileSpawn({ profile: input.profile, env, command: boxLaunch.bin, inspect: boxGrokPluginNames(boxLaunch) });
        if (profileSpawn !== null) await boxLaunch.syncProfile();
      } catch (error) {
        await boxLaunch.close();
        throw error;
      }
    }
    const command = boxLaunch?.bin ?? hostCommand!;

    // Design 2026-10-14 §1.2: a fresh credential per `grok agent stdio`
    // launch, carried by the ACP `mcpServers` entry (`session-tools.ts`); this
    // issue revokes the thread's previous one, and `onClosed` revokes this.
    const tools = await issueSessionToolsGrant(this.context, input.threadId, {
      agent: "grok",
      home: launchHomeKey(input.home),
      project: input.projectPath ?? input.cwd
    });
    const grant = tools.grant;

    // boxes: the box env, the servers that run here behind the bridge, and ours behind it too.
    let box: GrokBoxLaunch | undefined;
    let sessionEnv = env;
    if (boxLaunch !== undefined) {
      try {
        const boxEnv = boxLaunch.env({ ...env, ...profileSpawn?.env });
        const bridged = await grokBoxMcpServers({
          launch: boxLaunch,
          env: boxEnv.env,
          envUnset: boxEnv.unset,
          cwd: input.cwd,
          logger: this.context.logger
        });
        const sessionToolsBridge =
          grant !== undefined
            ? await boxLaunch.bridgeHttp("orquester", grant.url, { Authorization: grant.authorization })
            : undefined;
        box = {
          launch: boxLaunch,
          envUnset: boxEnv.unset,
          mcp: { bridged, ...(sessionToolsBridge !== undefined ? { sessionToolsBridge } : {}) }
        };
        sessionEnv = boxEnv.env;
      } catch (error) {
        grant?.revoke();
        await boxLaunch.close();
        throw error;
      }
    }

    const autoCompactPercent = await this.autoCompactPercentFor(input);
    const session: GrokSession = new GrokSession({
      ...(autoCompactPercent !== undefined ? { autoCompactPercent } : {}),
      ...(box !== undefined ? { box } : {}),
      ...(grant !== undefined
        ? {
            sessionTools: {
              url: grant.url,
              authorization: grant.authorization,
              instructions: grant.prepared.instructions,
              toolNames: grant.prepared.names,
              deny: grant.prepared.deny,
              deniedUrl: grant.deniedUrl
            }
          }
        : this.context.sessionTools !== undefined
          ? {
              // No grant: no tools, but every denied server — and a user's `orquester` — is still
              // shadowed (§12.1 never fails open).
              sessionTools: {
                instructions: "",
                toolNames: new Set<string>(),
                deny: tools.prepared?.deny ?? [],
                ...(tools.deniedUrl !== undefined ? { deniedUrl: tools.deniedUrl } : {})
              }
            }
          : {}),
      threadId: input.threadId,
      // boxes: the box's cwd (identity on a POSIX box).
      cwd: boxLaunch !== undefined ? boxLaunch.toBox(input.cwd) : input.cwd,
      home: input.home,
      ...(profileSpawn === null ? {} : { profileSpawn }),
      runtimeMode: input.runtimeMode,
      modelSelection: input.modelSelection,
      ...(input.resumeCursor === undefined ? {} : { resumeCursor: input.resumeCursor }),
      // Goals §5.3. `carryGoal` needs nothing here: a Grok goal lives in the
      // session's own files, which every account home shares, so a load
      // under the new account replays it like any other.
      knownGoal: input.knownGoal ?? null,
      now: () => this.context.clock.now().getTime(),
      command,
      env: sessionEnv,
      clientInfo: { name: "orquester", version: "1" },
      emit: this.emit,
      stamp: () => ({ eventId: this.context.ids.eventId(), createdAt: this.context.clock.nowIso() }),
      uuid: () => this.context.ids.uuid(),
      logRaw: (direction, frame) =>
        this.context.logRawFrame(input.threadId, { direction, frame }),
      logger: this.context.logger,
      // Under the host's own tmp dir: the overlay is ours, and `/tmp` is
      // unavailable under `ProtectSystem=strict`.
      overlayDir: join(this.context.tmpDir(), "grok-config", input.threadId),
      // A crashed child would otherwise leave a dead session in the map, so
      // `hasSession` stays true and `listSessions()` keeps reporting it to the
      // §3.3 reconcile and the drain-restart (Q1 #30).
      persistTaskSessions: async (launchId, sessions) => {
        const path = this.context.leftoverWorkPath?.(input.threadId);
        if (path !== undefined) {
          await recordLeftoverWork(path, { launchId, recordedAt: this.context.clock.nowIso(), sessions });
        }
      },
      onClosed: (threadId) => {
        grant?.revoke();
        // boxes: the session's bridge registrations go with it.
        void boxLaunch?.close();
        if (this.sessions.get(threadId) === session) {
          this.sessions.delete(threadId);
        }
        const sweep = session.sweepLeftovers();
        this.sweeps.add(sweep);
        void sweep.then(() => this.sweeps.delete(sweep));
      },
      ...(this.context.storeAttachment === undefined ? {} : { storeAttachment: this.context.storeAttachment }),
      resolveAttachmentPath: (threadId, attachmentId) => this.context.resolveAttachmentPath(threadId, attachmentId),
      mcpAppSnapshots: this.mcpAppSnapshots,
      homeDirs: [input.home.path, env["HOME"]].filter(
        (value): value is string => typeof value === "string" && value.length > 1
      )
    });

    if (profileSpawn === null) {
      // A profile home is no account home: the probe keeps reading the last Global one (a
      // profile's `GROK_HOME` has no credential of its own and a profile's own config).
      this.probeHome = input.home;
    }
    this.sessions.set(input.threadId, session);
    try {
      await session.start();
    } catch (error) {
      grant?.revoke();
      this.sessions.delete(input.threadId);
      await boxLaunch?.close();
      throw error;
    }

    // §4.6.4: refresh the per-cwd skill overlay off session start, forked so
    // it never delays the first turn. boxes: the box's skills are not this machine's to probe.
    if (boxLaunch === undefined) void this.refreshWorkspace(input.cwd).catch(() => undefined);

    return session.summary;
  }

  async sendTurn(input: SendTurnInput): Promise<SendTurnResult> {
    const text = input.input.trim();
    if (text.length > MAX_TURN_INPUT_CHARS) {
      throw new Error(`grok: turn input exceeds ${MAX_TURN_INPUT_CHARS} characters`);
    }
    // §4.6.5: a provider-side permission change would desynchronise the host's
    // runtime mode — and `/always-approve off` is additionally a no-op on this
    // CLI, so the user would believe they had changed something.
    if (isBlockedGrokCommand(text)) {
      throw grokBlockedCommandError();
    }
    if (text.length === 0 && input.attachments.length === 0) {
      // Grok does not declare `promptlessTurnContinuation`, so an empty
      // continuation is a validation error rather than a silently empty turn.
      throw new Error("grok: a turn needs text");
    }

    const session = this.requireSession(input.threadId);
    // References only (§4.1): the host owns the bytes, the adapter only ever
    // hands the agent a path it can read for itself.
    // boxes: a box session's attachments are copied into its box and named by their box path.
    const resolve =
      session.boxLaunch !== undefined
        ? session.boxLaunch.adapterContext(this.context).resolveAttachmentPath
        : this.context.resolveAttachmentPath;
    const attachments = await Promise.all(
      planAttachments(input.attachments, () => false).map(async ({ attachment, pathLabel }) => ({
        id: attachment.id,
        name: pathLabel,
        path: await resolve(input.threadId, attachment.id),
        ...(attachment.mimeType === undefined ? {} : { mimeType: attachment.mimeType })
      }))
    );
    const result = await session.sendTurn({
      text,
      attachments,
      ...(input.modelSelection === undefined ? {} : { modelSelection: input.modelSelection }),
      interactionMode: input.interactionMode
    });
    return { turnId: result.turnId, resumeCursor: result.resumeCursor };
  }

  async interruptTurn(threadId: string, turnId?: string): Promise<void> {
    const session = this.sessions.get(threadId);
    if (session === undefined) {
      return;
    }
    await session.interrupt(turnId);
  }

  async respondToApproval(
    threadId: string,
    requestId: string,
    decision: ApprovalDecision,
    // A redirect declines as any decline does (`reject_once`): ACP's permission reply takes no
    // reason, and the host's steer that follows carries the user's message.
    _options?: ApprovalResponseOptions
  ): Promise<void> {
    this.requireSession(threadId).respondToApproval(requestId, decision);
    await Promise.resolve();
  }

  /**
   * The host's cancel (`options.cancel`: a Stop, the session's stop, a closed
   * tab) withdraws the question — `{outcome: "cancelled"}` to the CLI, as the
   * adapter's own teardown answers it. Passed through as an answer, its `{}`
   * reached the CLI as `{outcome: "accepted", answers: {}}`: the user had
   * answered, nothing. A user's own answer, an empty one or a skip included,
   * stays an answer.
   */
  async respondToUserInput(
    threadId: string,
    requestId: string,
    answers: Record<string, unknown>,
    options?: { cancel?: boolean }
  ): Promise<void> {
    const session = this.requireSession(threadId);
    if (options?.cancel === true) {
      session.withdrawUserInput(requestId);
    } else {
      session.respondToUserInput(requestId, answers);
    }
    await Promise.resolve();
  }

  /**
   * Compaction is the `/compact` slash command sent as an ordinary turn —
   * there is no compaction RPC. The boundary comes back on the private
   * channel as `auto_compact_completed`, which the normaliser turns into
   * `thread.state.changed {compacted, beforeTokens, afterTokens}`; without
   * that channel compaction is invisible.
   */
  async compact(threadId: string): Promise<void> {
    const session = this.requireSession(threadId);
    if (session.hasActiveTurn) {
      throw new Error("grok: cannot compact while a turn is running");
    }
    await session.sendTurn({ text: "/compact", interactionMode: "default" });
  }

  /**
   * The provider-side snapshot used to reconcile after a restart.
   *
   * Grok exposes no transcript RPC, and `session/load` replays only a fraction
   * of the history (39 events produced, 5 replayed), so the only honest source
   * is what this adapter itself observed: one opaque item per settled turn,
   * carrying the provider's own prompt id and stop reason. §4.1 calls the
   * items opaque, and that is exactly what they are here.
   */
  /**
   * E6: rebuild a timeline for a thread whose history the host has never seen
   * — a §6.1 resume of somebody else's conversation, or one whose
   * `events.ndjson` predates this host.
   *
   * Grok has no transcript RPC; the only source is what `session/load`
   * replays — the session's persisted update log, its chunks coalesced
   * (README 10: capture `02` produced 39 events, replay returned 5 with the
   * same text). Each turn comes back as its prompt, reasoning, answer and one
   * row per tool call (`history.ts`), and every projected turn reports
   * `tokenUsage: unavailable`. A thread with nothing replayed projects `[]`.
   *
   * The replay needs a signed-in identity: `session/load` under a home with
   * no login answers "Authentication required", the session never opens and
   * nothing reaches here — a resume must launch under an account that works.
   */
  projectHistory(snapshot: ThreadSnapshot): RuntimeEvent[] {
    return projectGrokHistory(snapshot, {
      threadId: snapshot.threadId,
      stamp: () => ({ eventId: this.context.ids.eventId(), createdAt: this.context.clock.nowIso() })
    });
  }

  async readThread(threadId: string): Promise<ThreadSnapshot> {
    const session = this.requireSession(threadId);
    return { threadId: session.threadId, turns: session.turns };
  }

  /**
   * §4.5: **no rollback.** Validated first so a malformed request is still a
   * validation error, then always refused — a provider that cannot roll back
   * its conversation must reject the operation rather than half-perform it
   * (§10), and the refusal happens at step 2 of §5.5, before anything on disk
   * or in the provider is touched. A `target` changes nothing: there is no
   * turn to find.
   */
  async rollbackThread(
    threadId: string,
    numTurns: number,
    _target?: RollbackTarget
  ): Promise<never> {
    this.requireSession(threadId);
    if (!Number.isInteger(numTurns) || numTurns < 1) {
      throw new Error("grok: numTurns must be an integer >= 1");
    }
    return await Promise.reject(
      new Error("Grok sessions do not support provider-side conversation rollback.")
    );
  }

  listSessions(): ProviderSession[] {
    return [...this.sessions.values()].map((session) => session.summary);
  }

  hasSession(threadId: string): boolean {
    return this.sessions.has(threadId);
  }

  backgroundTaskLive(threadId: string, taskId: string): boolean | undefined {
    // The CLI that reported it is gone: nothing of this thread reports on it.
    const session = this.sessions.get(threadId);
    if (session === undefined) return false;
    return session.backgroundTaskLive(taskId);
  }

  /**
   * MCP Apps (spec 2026-10-14 §3), through the thread's live session. Grok
   * has no additive context channel for a turn (ACP's `session/prompt` takes
   * content blocks only, which would read as the user's own words), so an
   * app's `ui/update-model-context` is not offered.
   */
  readonly mcpApps: AdapterMcpApps = {
    modelContext: false,
    listTools: async (threadId, server) => await this.appSession(threadId).mcpListTools(server),
    callTool: async (threadId, input) => await this.appSession(threadId).mcpCallTool(input),
    readResource: async (threadId, input) => await this.appSession(threadId).mcpReadResource(input)
  };

  /**
   * The live session's own catalog (an Agent Profile chat's composer): the commands of its last
   * `available_commands_update` (skills and plugin commands included, the two refused names left
   * out) and the skills `grok inspect` lists under the session's own home and profile. `null`
   * until the session reported its commands.
   */
  async sessionCatalog(threadId: string): Promise<SessionCatalog | null> {
    const session = this.sessions.get(threadId);
    if (session === undefined || session.isStopped || session.slashCommands.length === 0) return null;
    let skills = this.sessionSkills.get(session);
    if (skills === undefined) {
      skills = this.inspectSessionSkills(session);
      this.sessionSkills.set(session, skills);
    }
    return { slashCommands: mergeCommands([COMPACT_SLASH_COMMAND], session.slashCommands), skills: await skills };
  }

  /** One `grok inspect` per session; a failed one is not kept, so the next read tries again. */
  private async inspectSessionSkills(session: GrokSession): Promise<Skill[]> {
    const { env, cwd } = session.inspectTarget;
    let skills: Skill[] | null;
    const boxLaunch = session.boxLaunch;
    if (boxLaunch !== undefined) {
      // boxes: what the session loads is the box's — inspected there, with the session's env.
      const output = await runInBox(boxLaunch.connection, {
        command: boxLaunch.bin,
        args: ["inspect", "--json"],
        env,
        cwd,
        timeoutMs: AGENT_HOST_DEADLINES.probeMs,
        maxOutputBytes: 8 * 1024 * 1024,
        label: "grok inspect in the box"
      }).catch(() => null);
      skills = output !== null && output.code === 0 ? parseGrokInspectSkills(output.stdout) : null;
    } else {
      const command = await this.context.resolveBin("grok");
      skills = command === null ? null : await probeSkills(command, env, cwd);
    }
    if (skills === null) {
      this.sessionSkills.delete(session);
      return [];
    }
    return skills;
  }

  private appSession(threadId: string): GrokSession {
    const session = this.sessions.get(threadId);
    if (session === undefined || session.isStopped) {
      throw new McpAppSessionUnavailableError();
    }
    return session;
  }

  async stopSession(threadId: string, options?: { endedByUser?: boolean }): Promise<void> {
    const session = this.sessions.get(threadId);
    if (session === undefined) {
      return;
    }
    this.sessions.delete(threadId);
    // Anything but the user's end — an account, permission-mode or cwd
    // restart, a stale session — is a restart of a thread that goes on.
    await this.track(session.stop({ ...options, cause: "restart" }));
  }

  /**
   * Stop every session and wait for EVERY stop in flight — this call's, an
   * earlier call's, a restart's — and every sweep a session's own exit
   * started. Every call waits for the same set, so the second of the host's
   * two calls cannot return before the first one's stops have swept and
   * written their rows. A failed stop fails the call only once the others
   * are done.
   */
  async stopAll(): Promise<void> {
    const sessions = [...this.sessions.values()];
    this.sessions.clear();
    for (const session of sessions) {
      // The host's teardown — a deploy's drain-restart included — is never the
      // user ending a session: the work each left running is remembered.
      void this.track(session.stop({ cause: "host" }));
    }
    const results = await Promise.allSettled([...this.stopping, ...this.sweeps]);
    const failure = results.find((result): result is PromiseRejectedResult => result.status === "rejected");
    if (failure !== undefined) {
      throw failure.reason;
    }
  }

  /** Keep `stop` in {@link stopping} until it settles, and hand it back. */
  private track(stop: Promise<void>): Promise<void> {
    this.stopping.add(stop);
    const forget = (): void => {
      this.stopping.delete(stop);
    };
    void stop.then(forget, forget);
    return stop;
  }

  /**
   * The user is ending the thread's session, and the host is about to answer
   * its cards (`AgentAdapter.prepareUserEnd`): the live session records its
   * work while the CLI lives and marks the end as the user's
   * (`GrokSession.prepareUserEnd`).
   */
  async prepareUserEnd(threadId: string): Promise<void> {
    await this.sessions.get(threadId)?.prepareUserEnd();
  }

  /**
   * The user ended the thread's session: stop what EARLIER launches left
   * running — a deploy, a restart or a crash ended them without the user —
   * from the thread's `leftover-work.json`, each launch by its own marker in
   * its own recorded sessions, then forget them (`support/leftover-work.ts`).
   * The live session, if any, was stopped first and swept its own launch's.
   */
  async sweepEndedSession(threadId: string): Promise<void> {
    const path = this.context.leftoverWorkPath?.(threadId);
    if (path === undefined) {
      return;
    }
    const result = await sweepLeftoverWork(path);
    if (result.found > 0) {
      this.context.logger.debug("grok: stopped the work earlier launches left running", { threadId, ...result });
    }
  }

  /**
   * The user's limit for the chat's model as the CLI takes it, a percentage of the window — which
   * only the catalogue knows before the CLI runs, so a start ahead of the first probe waits for it.
   */
  private async autoCompactPercentFor(input: StartSessionInput): Promise<number | undefined> {
    const slug = input.modelSelection.model;
    const tokens = input.autoCompactLimits?.[slug];
    if (tokens === undefined) return undefined;
    const windowOf = (snapshot: ProviderSnapshot | null): number | undefined =>
      snapshot?.models.find((model) => model.slug === slug)?.contextWindow;
    const window = windowOf(this.lastSnapshot) ?? windowOf(await this.refreshSnapshot().catch(() => null));
    if (window === undefined) {
      this.context.logger.warn("grok: the model's context window is unknown; its autocompact limit is not applied", {
        threadId: input.threadId,
        model: slug
      });
      return undefined;
    }
    return grokAutoCompactPercent(tokens, window);
  }

  // ------------------------------------------------------------- snapshot

  /**
   * One call, not two (§4.1). Refreshes are serialised so two clients opening
   * Settings cannot run two probes.
   */
  async refreshSnapshot(input?: { cwd?: string }): Promise<ProviderSnapshot> {
    if (input?.cwd !== undefined) {
      await this.refreshWorkspace(input.cwd);
      if (this.lastSnapshot !== null) {
        return this.withWorkspaces(this.lastSnapshot);
      }
    }
    if (this.refreshInFlight !== null) {
      return await this.refreshInFlight;
    }
    const work = this.runProbe(input?.cwd);
    this.refreshInFlight = work;
    try {
      return await work;
    } finally {
      this.refreshInFlight = null;
    }
  }

  private async runProbe(cwd?: string): Promise<ProviderSnapshot> {
    const command = await this.context.resolveBin("grok");
    const env = this.context.buildEnv({ threadId: "probe", home: this.probeHome });
    const probe = await probeGrok({
      command,
      env,
      cwd: cwd ?? this.context.tmpDir(),
      clientInfo: { name: "orquester-probe", version: "1" },
      logger: this.context.logger
    });

    // §4.5: "typed probe errors so a failure never caches an empty catalogue".
    // One timed-out `grok inspect --json` must not blank the Settings card and
    // the composer's skill menu (R4 #5); the per-cwd overlay already had this
    // rule, the machine-level snapshot did not.
    const previous = this.lastSnapshot;
    const keep = <T>(next: T[], stale: boolean, before: T[] | undefined): T[] =>
      stale && before !== undefined && before.length > 0 ? before : next;

    const snapshot: ProviderSnapshot = {
      id: ADAPTER_ID,
      refIds: [...GROK_REF_IDS],
      installed: probe.installed,
      version: probe.version,
      status: probe.status,
      ...(probe.message === undefined ? {} : { message: probe.message }),
      auth: probe.auth,
      checkedAt: this.context.clock.nowIso(),
      models: keep(probe.models, probe.unavailable.models, previous?.models),
      slashCommands: keep(
        probe.slashCommands.length > 0 ? probe.slashCommands : [COMPACT_SLASH_COMMAND],
        probe.unavailable.slashCommands,
        previous?.slashCommands
      ),
      skills: keep(probe.skills, probe.unavailable.skills, previous?.skills),
      capabilities: GROK_CAPABILITIES
    };
    this.lastSnapshot = snapshot;
    return this.withWorkspaces(snapshot);
  }

  private withWorkspaces(snapshot: ProviderSnapshot): ProviderSnapshot {
    const overlays = [...this.workspaceSnapshots.values()];
    // A live session's `available_commands_update` carries the REAL catalog —
    // 69 commands against the 7 `initialize` advertises — so any live session
    // beats the probe, and the last update wins because the list grows as
    // plugins load (observation 20).
    const live = [...this.sessions.values()].map((session) => session.slashCommands).find((list) => list.length > 0);
    return {
      ...snapshot,
      ...(live === undefined ? {} : { slashCommands: mergeCommands(snapshot.slashCommands, live) }),
      ...(overlays.length === 0 ? {} : { workspaceSnapshots: overlays })
    };
  }

  /**
   * Only **skills** are re-scoped per cwd for Grok — the command list is
   * machine-level. A probe that comes back empty never blanks a non-empty
   * cached list, and at most 16 cwds are retained, oldest evicted.
   */
  private async refreshWorkspace(cwd: string): Promise<void> {
    const command = await this.context.resolveBin("grok");
    if (command === null) {
      return;
    }
    const env = this.context.buildEnv({
      threadId: "probe",
      home: this.probeHome,
      extraEnv: GROK_EXTRA_ENV
    });
    const skills = await probeSkills(command, env, cwd);
    const previous = this.workspaceSnapshots.get(cwd);
    // `null` is "could not read"; an empty array is a real, empty directory.
    if (skills === null) {
      return;
    }
    if (skills.length === 0 && previous !== undefined && previous.skills.length > 0) {
      return;
    }
    this.workspaceSnapshots.delete(cwd);
    this.workspaceSnapshots.set(cwd, {
      cwd,
      checkedAt: this.context.clock.nowIso(),
      // The machine-level catalog is the command source; the overlay carries
      // only skills, per §4.6.4.
      slashCommands: this.lastSnapshot?.slashCommands ?? [COMPACT_SLASH_COMMAND],
      skills
    });
    while (this.workspaceSnapshots.size > MAX_WORKSPACE_SNAPSHOTS) {
      const oldest = this.workspaceSnapshots.keys().next().value;
      if (oldest === undefined) {
        break;
      }
      this.workspaceSnapshots.delete(oldest);
    }
  }

  private requireSession(threadId: string): GrokSession {
    const session = this.sessions.get(threadId);
    if (session === undefined || session.isStopped) {
      throw new Error(`grok: no live session for thread ${threadId}`);
    }
    return session;
  }
}

function mergeCommands(
  base: ReadonlyArray<{ name: string; description?: string; input?: { hint: string } }>,
  live: ReadonlyArray<{ name: string; description?: string; input?: { hint: string } }>
): Array<{ name: string; description?: string; input?: { hint: string } }> {
  const byName = new Map(base.map((command) => [command.name, command]));
  for (const command of live) {
    // The same two names the probe filters are filtered here too: a live
    // catalog must not smuggle back a command the host refuses to forward.
    if (command.name.toLowerCase() === "always-approve" || command.name.toLowerCase() === "context") {
      continue;
    }
    byName.set(command.name, command);
  }
  return [...byName.values()];
}

/**
 * §4.6.5(c) / §4.6.6: Grok's `/always-approve` is **refused**, because a
 * provider-side permission change would desynchronise the host's runtime mode
 * — and on this CLI it is additionally a no-op, so the user would believe they
 * had changed something (README 6).
 *
 * Exported so the refusal can happen where it can still be a 400: the composer
 * pre-check and the host's `decide("turn")` both need the same predicate, and
 * by the time `sendTurn` throws, the user message has already been committed
 * (R2 #7). The adapter keeps the check as the backstop.
 */
export function isBlockedGrokCommand(text: string): boolean {
  return /^\/always-approve(?:\s|$)/i.test(text.trim());
}

/** The message the refusal carries, pointing at the control that does work. */
export const GROK_BLOCKED_COMMAND_MESSAGE =
  "Change permissions with the permission selector on the composer instead of /always-approve.";

/**
 * A refusal shaped so the host answers `400 INVALID_COMMAND` rather than
 * letting it surface as a failed-turn activity.
 */
function grokBlockedCommandError(): Error & { code: string; status: number } {
  return Object.assign(new Error(GROK_BLOCKED_COMMAND_MESSAGE), {
    code: "INVALID_COMMAND",
    status: 400
  });
}

export const createGrokAdapter: AdapterFactory = async (
  context: AdapterContext
): Promise<AgentAdapter> => {
  return new GrokAdapter(context);
};
