/**
 * Agent host — the Claude adapter (spec §4.5 Claude).
 *
 * Ported from T3 Code (MIT):
 * `apps/server/src/provider/Layers/ClaudeAdapter.ts` and
 * `apps/server/src/provider/Layers/ClaudeProvider.ts`, translated from Effect
 * into plain promises and corrected against the traffic captured from the CLI
 * installed on this host (`apps/daemon/test/fixtures/claude/README.md`).
 *
 * The SDK's `query()` drives one CLI per thread with a streaming input kept
 * open across turns; `pathToClaudeCodeExecutable` is always the
 * registry-resolved `claude`, never the SDK's bundled copy (§10); env is
 * `CLAUDE_CONFIG_DIR` only, because relocating `HOME` also relocates the
 * keychain lookup and the CLI then reports "Not logged in" (§4.5).
 */

import * as nodeOs from "node:os";

import type {
  AccountHome,
  ApprovalDecision,
  ProviderSession,
  ProviderSnapshot,
  RuntimeEvent,
  ThreadSnapshot,
  WorkspaceSnapshot
} from "@orquester/api/agent-chat";

import type {
  AdapterContext,
  AdapterFactory,
  AgentAdapter,
  SendTurnInput,
  SendTurnResult,
  StartSessionInput
} from "../../adapter.ts";
import { AsyncEventQueue } from "./async-queue.ts";
import { claudeConfigDir, claudeJsonPath } from "./config-dir.ts";
import { claudeTurnBoundariesFromCursor, readClaudeResumeCursor, type ClaudeResumeCursor } from "./cursor.ts";
import { defaultClaudeAdapterDeps, type ClaudeAdapterDeps } from "./deps.ts";
import { CLAUDE_FORK_EMPTY_HISTORY, claudeRewindCursor, forkClaudeAtTurn, forkClaudeConversation } from "./fork.ts";
import { createClaudeHistoryReader } from "./history.ts";
import {
  claudeVersionGateMessage,
  meetsMinimumClaudeVersion,
  FALLBACK_CLAUDE_MODELS
} from "./models.ts";
import {
  buildClaudeSnapshot,
  buildClaudeWorkspaceSnapshot,
  CLAUDE_CAPABILITIES,
  CLAUDE_PROBE_CACHE_MS,
  CLAUDE_REF_IDS,
  mergeWorkspaceSnapshot,
  pendingClaudeSnapshot,
  probeClaudeCapabilities,
  probeClaudeVersion,
  type ClaudeProbeResult
} from "./probe.ts";
import { loadClaudeProfileLaunch } from "./profile-launch.ts";
// boxes:
import { prepareClaudeBoxSession } from "./box-launch.ts";
import { projectClaudeHistory } from "./project-history.ts";
import { ClaudeSession } from "./session.ts";
import type { ClaudeScopedLimitNames } from "./usage.ts";

/** The registry id whose `bin` the SDK is pointed at. */
const DEFAULT_REF_ID = "claude";

interface StartRecord {
  input: StartSessionInput;
  cursor: ClaudeResumeCursor | undefined;
}

export const createClaudeAdapter: AdapterFactory = async (
  context: AdapterContext
): Promise<AgentAdapter> => createClaudeAdapterWith(context, defaultClaudeAdapterDeps());

/**
 * The tested seam. Production calls {@link createClaudeAdapter}; the lifecycle
 * tests inject a scripted `query` and a fake `spawn` so the real adapter runs
 * against a peer that speaks the same surface (§9).
 */
export async function createClaudeAdapterWith(
  context: AdapterContext,
  deps: ClaudeAdapterDeps
): Promise<AgentAdapter> {
  const events = new AsyncEventQueue<RuntimeEvent>();
  const sessions = new Map<string, ClaudeSession>();
  const starts = new Map<string, StartRecord>();

  let snapshot: ProviderSnapshot | undefined;
  let snapshotKey: string | undefined;
  let snapshotAtMs = 0;
  /**
   * Keyed by the probe key, not a single slot: a Settings-wide probe and a
   * per-project probe issued together must not hand one caller the other's
   * snapshot, which silently dropped the §4.6.4 per-cwd overlay for that call.
   */
  const inFlight = new Map<string, Promise<ProviderSnapshot>>();
  let scopedLimitNames: ClaudeScopedLimitNames = {};
  let workspaceSnapshots: WorkspaceSnapshot[] = [];
  let usageStale = false;

  const onHostAbort = (): void => {
    stopAll()
      .catch((error: unknown) => {
        context.logger.error("claude: failed to stop sessions on host shutdown", error);
      })
      .finally(() => events.close());
  };
  if (context.signal.aborted) {
    // An `abort` listener added to an ALREADY aborted signal never fires, so a
    // host shutting down during adapter acquisition would leave every session
    // running and the ingestion iterator hanging on a queue nobody closes.
    onHostAbort();
  } else {
    context.signal.addEventListener("abort", onHostAbort, { once: true });
  }

  const emit = (batch: readonly RuntimeEvent[]): void => {
    events.pushAll(batch);
  };

  /**
   * The probe's environment. With no `home` it runs under the **host's** own
   * identity — it never authenticates and never opens a session (§4.1) — but
   * when the caller names the thread's account home, `auth`, the subscription
   * label and the usage windows describe the identity the thread actually runs
   * under rather than the daemon user's login. The 5-minute cache is keyed on
   * the resulting config dir exactly as §4.5 prescribes.
   */
  const probeEnv = (home?: AccountHome): Record<string, string> =>
    context.buildEnv({
      threadId: "agent-chat-probe",
      home: home ?? { kind: "system", path: "" }
    });

  async function refreshSnapshot(input?: {
    cwd?: string;
    home?: AccountHome;
  }): Promise<ProviderSnapshot> {
    const cwd = input?.cwd;
    const binaryPath = await context.resolveBin(DEFAULT_REF_ID);
    const env = probeEnv(input?.home);
    const configDir = claudeConfigDir(env);
    const key = `${binaryPath ?? ""}\u0000${configDir}\u0000${cwd ?? ""}`;
    const fresh =
      snapshot !== undefined &&
      snapshotKey === key &&
      !usageStale &&
      context.clock.now().getTime() - snapshotAtMs < CLAUDE_PROBE_CACHE_MS;
    if (fresh && snapshot !== undefined) {
      return withWorkspaces(snapshot);
    }
    // Refreshes are serialised per key: two clients opening Settings must not
    // run two probes (§3.2).
    const pending = inFlight.get(key);
    if (pending !== undefined) {
      return pending;
    }
    const run = (async () => {
      try {
        let version: string | null = null;
        let probe: ClaudeProbeResult | undefined;
        if (binaryPath !== null) {
          version = await probeClaudeVersion({
            deps,
            executablePath: binaryPath,
            env,
            cwd: cwd ?? nodeOs.homedir()
          });
          if (meetsMinimumClaudeVersion(version)) {
            probe = await probeClaudeCapabilities({
              deps,
              executablePath: binaryPath,
              env,
              ...(cwd !== undefined ? { cwd } : {})
            });
          }
        }
        const built = buildClaudeSnapshot({
          checkedAt: context.clock.nowIso(),
          binaryPath,
          version,
          probe,
          ...(cwd !== undefined ? { cwd } : {}),
          configDir
        });
        scopedLimitNames = built.scopedLimitNames;
        for (const session of sessions.values()) {
          session.normalizer.scopedLimitNames = scopedLimitNames;
        }
        if (cwd !== undefined) {
          workspaceSnapshots = mergeWorkspaceSnapshot(
            workspaceSnapshots,
            await buildClaudeWorkspaceSnapshot({
              cwd,
              configDir,
              ...(env.CLAUDE_CODE_PLUGIN_CACHE_DIR !== undefined ? { pluginCacheDir: env.CLAUDE_CODE_PLUGIN_CACHE_DIR } : {}),
              checkedAt: built.snapshot.checkedAt,
              slashCommands: built.snapshot.slashCommands
            })
          );
        }
        snapshot = built.snapshot;
        snapshotKey = key;
        snapshotAtMs = context.clock.now().getTime();
        usageStale = false;
        return withWorkspaces(built.snapshot);
      } finally {
        inFlight.delete(key);
      }
    })();
    inFlight.set(key, run);
    return run;
  }

  function withWorkspaces(base: ProviderSnapshot): ProviderSnapshot {
    return workspaceSnapshots.length > 0 ? { ...base, workspaceSnapshots } : base;
  }

  function models(): ProviderSnapshot["models"] {
    return snapshot?.models ?? [...FALLBACK_CLAUDE_MODELS];
  }

  async function ensureVersionGate(): Promise<string> {
    const binaryPath = await context.resolveBin(DEFAULT_REF_ID);
    if (binaryPath === null) {
      throw new Error(
        "The claude CLI is not installed or could not be resolved. Install it from Settings → Agents."
      );
    }
    const current = snapshot?.version ?? null;
    if (current !== null && meetsMinimumClaudeVersion(current)) {
      return binaryPath;
    }
    const version = await probeClaudeVersion({
      deps,
      executablePath: binaryPath,
      env: probeEnv(),
      cwd: nodeOs.homedir()
    });
    // A version gate refuses rather than degrades (§10): an out-of-range CLI
    // is never started and told to fail on the first unrecognised frame.
    if (!meetsMinimumClaudeVersion(version)) {
      throw new Error(claudeVersionGateMessage(version));
    }
    return binaryPath;
  }

  async function startSession(input: StartSessionInput): Promise<ProviderSession> {
    const existing = sessions.get(input.threadId);
    if (existing) {
      // One live session per thread: a resume cursor must never be advanced by
      // two processes (§3.1).
      await existing.stop("Replaced by a new session for this thread.");
    }

    // boxes: a box thread's CLI is the box's, gated in the box (`box-launch.ts`).
    const executablePath = input.box !== undefined ? null : await ensureVersionGate();
    // The host attaches the launcher's extra env (the daemon-composed
    // `launchEnv`); the adapter passes it through untouched (§4.5).
    const env = context.buildEnv({ threadId: input.threadId, home: input.home });
    const cursor = readClaudeResumeCursor(input.resumeCursor, input.threadId);
    if (input.requireResume && cursor === undefined) {
      throw new Error("Cannot rewind without a saved Claude conversation.");
    }

    // An Agent Profile thread launches from its prepared directory; one that cannot be read
    // fails the start here — never a Global launch (spec 2026-10-18 §2).
    const profileWhere = { configDir: claudeConfigDir(env), claudeJson: claudeJsonPath(env), home: env.HOME ?? nodeOs.homedir() };
    // boxes: a box project's files are in its box, so its profile launch is loaded once the box
    // launch is up, reading the project through the box (`box-launch.ts`).
    const hostProfileLaunch = input.box === undefined ? await loadClaudeProfileLaunch(input, profileWhere) : null;

    // boxes (spec 2026-10-19 §8.5): sync, the box's CLI, a brokered token, bridged MCP servers.
    const box =
      input.box !== undefined
        ? await prepareClaudeBoxSession({
            context,
            start: { ...input, box: input.box },
            hostEnv: env,
            resumeSessionId: cursor?.resume,
            loadProfileLaunch: (project) => loadClaudeProfileLaunch(input, { ...profileWhere, ...project })
          })
        : undefined;
    const profileLaunch = box !== undefined ? (box.profileLaunch ?? null) : hostProfileLaunch;

    if (snapshot === undefined) {
      // A first session should not wait on a full probe, but it must not run
      // with an empty model catalogue either; the probe is cheap and cached.
      await refreshSnapshot({ cwd: input.cwd, home: input.home }).catch(() => undefined);
    }

    const session = new ClaudeSession({
      // boxes: attachments are copied into the box and named by their box path.
      context: box !== undefined ? box.launch.adapterContext(context) : context,
      deps,
      threadId: input.threadId,
      cwd: input.cwd,
      home: input.home,
      runtimeMode: input.runtimeMode,
      modelSelection: input.modelSelection,
      models: models(),
      executablePath: box?.executablePath ?? executablePath ?? "",
      env,
      ...(box !== undefined ? { box } : {}),
      ...(cursor !== undefined ? { resumeCursor: cursor } : {}),
      ...(input.knownGoal !== undefined ? { knownGoal: input.knownGoal } : {}),
      ...(input.autoCompactLimits !== undefined ? { autoCompactLimits: input.autoCompactLimits } : {}),
      ...(input.prefetchHistory === true ? { prefetchHistory: true } : {}),
      ...(profileLaunch !== null ? { profileLaunch } : {}),
      scopedLimitNames,
      emit,
      onClosed: (closed) => {
        // §4.1 "cursor per turn", plus Claude's own refresh on every assistant
        // message: the cursor a lazy recovery resumes from is the one the
        // dying session last held, not the one `sendTurn` happened to return.
        // The same for the goal: the thread now shows the last goal the dying
        // session reported, not the one the host passed when it started, and
        // that is what the next session must compare against (goals §6).
        // Only the thread's CURRENT session writes its record: a session
        // that was already replaced has nothing left to say about the next
        // start, and its late write once overwrote the new session's.
        if (sessions.get(closed.threadId) !== closed) {
          return;
        }
        const start = starts.get(closed.threadId);
        const latest = closed.currentCursor();
        if (start !== undefined) {
          starts.set(
            closed.threadId,
            {
              input: { ...start.input, knownGoal: closed.trackedGoal },
              cursor: latest ?? start.cursor
            }
          );
        }
        sessions.delete(closed.threadId);
      },
      onUsageLimitsStale: () => {
        usageStale = true;
      }
    });
    sessions.set(input.threadId, session);
    starts.set(input.threadId, { input, cursor });

    try {
      const record = await session.start();
      starts.set(input.threadId, { input, cursor: session.currentCursor() ?? cursor });
      // The per-cwd skills overlay is refreshed off the session start, forked
      // so it never delays the turn (§4.6.4), under the thread's own home so
      // the user-scope skills are that account's.
      refreshWorkspace(input.cwd, input.home);
      return record;
    } catch (error) {
      sessions.delete(input.threadId);
      // boxes: a start that failed early releases its bridge registrations (idempotent).
      await box?.launch.close();
      throw error;
    }
  }

  function refreshWorkspace(cwd: string, home?: AccountHome): void {
    void (async () => {
      try {
        const env = probeEnv(home);
        workspaceSnapshots = mergeWorkspaceSnapshot(
          workspaceSnapshots,
          await buildClaudeWorkspaceSnapshot({
            cwd,
            configDir: claudeConfigDir(env),
            ...(env.CLAUDE_CODE_PLUGIN_CACHE_DIR !== undefined ? { pluginCacheDir: env.CLAUDE_CODE_PLUGIN_CACHE_DIR } : {}),
            checkedAt: context.clock.nowIso(),
            // The machine list rides along, or the client's
            // `overlay.slashCommands ?? provider.slashCommands` resolves to an
            // EMPTY array and the tab has no provider commands at all.
            slashCommands: snapshot?.slashCommands ?? []
          })
        );
      } catch {
        // Best effort: a failed scan keeps the previous overlay.
      }
    })();
  }

  /** §4.1 lazy recovery: a crashed session is indistinguishable from a fresh one. */
  async function ensureSession(threadId: string): Promise<ClaudeSession> {
    const live = sessions.get(threadId);
    if (live?.isAlive === true) {
      return live;
    }
    if (live !== undefined) {
      // Dead, or still dying: its teardown — goal reads settling,
      // `session.exited`, `onClosed` writing the record this recovery resumes
      // from — must be OVER before the next session starts. Started in that
      // gap, the new session's events preceded the old `session.exited`.
      await live.untilClosed();
      const next = sessions.get(threadId);
      if (next?.isAlive === true) {
        return next;
      }
    }
    const start = starts.get(threadId);
    if (start === undefined) {
      throw new Error(`No Claude session has been started for thread ${threadId}.`);
    }
    await startSession({
      ...start.input,
      ...(start.cursor !== undefined ? { resumeCursor: start.cursor } : {})
    });
    const recovered = sessions.get(threadId);
    if (recovered === undefined) {
      throw new Error(`Could not recover the Claude session for thread ${threadId}.`);
    }
    return recovered;
  }

  async function sendTurn(input: SendTurnInput): Promise<SendTurnResult> {
    if (
      input.continuation === true &&
      input.input.trim().length === 0 &&
      input.attachments.length === 0
    ) {
      // Promptless continuation is validated, not assumed (§4.1): Claude does
      // not declare `promptlessTurnContinuation`.
      throw new Error(
        "Claude cannot continue a turn without a prompt. Send the continuation text with the turn."
      );
    }
    const session = await ensureSession(input.threadId);
    // boxes (spec 2026-10-19 §7): a box CLI's login file is rewritten before it runs short — the
    // running CLI re-reads it on its next request, so no restart is needed.
    await session.boxLaunch?.refreshCredentials();
    const result = await session.sendTurn({
      text: input.input,
      attachments: input.attachments,
      ...(input.modelSelection !== undefined ? { modelSelection: input.modelSelection } : {}),
      interactionMode: input.interactionMode
    });
    const start = starts.get(input.threadId);
    if (start !== undefined && result.resumeCursor !== undefined) {
      starts.set(input.threadId, { ...start, cursor: result.resumeCursor });
    }
    return {
      turnId: result.turnId,
      ...(result.resumeCursor !== undefined ? { resumeCursor: result.resumeCursor } : {})
    };
  }

  async function stopAll(): Promise<void> {
    await Promise.all([...sessions.values()].map((session) => session.stop("Host is stopping.")));
    sessions.clear();
  }

  function historyFor(threadId: string, home: AccountHome, cwd: string) {
    return createClaudeHistoryReader({
      env: context.buildEnv({ threadId, home }),
      cwd,
      hostConfigDir: deps.hostConfigDir,
      spawn: deps.spawn,
      nodePath: deps.nodePath
    });
  }

  const adapter: AgentAdapter = {
    id: "claude",
    capabilities: CLAUDE_CAPABILITIES,

    startSession,
    async startRewoundSession(input, target) {
      const { threadId, home, cwd } = input;
      const cursor = readClaudeResumeCursor(input.resumeCursor, threadId);
      if (!cursor) throw new Error(CLAUDE_FORK_EMPTY_HISTORY);
      const fork = await forkClaudeAtTurn(historyFor(threadId, home, cwd), {
        sessionId: cursor.resume,
        resumeSessionAt: cursor.resumeSessionAt,
        cwd,
        boundaries: claudeTurnBoundariesFromCursor(cursor),
        firstRemovedTurnId: target.firstRemovedTurnId
      });
      return startSession({
        ...input,
        requireResume: fork.sessionId !== null,
        resumeCursor: claudeRewindCursor(threadId, fork),
        prefetchHistory: false
      });
    },

    sendTurn,

    async interruptTurn(threadId, turnId) {
      await sessions.get(threadId)?.interruptTurn(turnId);
    },

    async respondToApproval(threadId, requestId, decision: ApprovalDecision, options) {
      const session = sessions.get(threadId);
      if (session === undefined) {
        throw new Error(`No live Claude session for thread ${threadId}.`);
      }
      session.respondToApproval(requestId, decision, options);
    },

    async respondToUserInput(threadId, requestId, answers) {
      const session = sessions.get(threadId);
      if (session === undefined) {
        throw new Error(`No live Claude session for thread ${threadId}.`);
      }
      session.respondToUserInput(requestId, answers);
    },

    async compact(threadId) {
      const session = await ensureSession(threadId);
      await session.compact();
    },

    async backgroundTasks(threadId, toolUseId) {
      const session = sessions.get(threadId);
      if (session === undefined) {
        throw new Error(`No live Claude session for thread ${threadId}.`);
      }
      return session.backgroundTasks(toolUseId);
    },

    async sessionCatalog(threadId) {
      return (await sessions.get(threadId)?.catalog()) ?? null;
    },

    async stopTask(threadId, taskId) {
      const session = sessions.get(threadId);
      if (session === undefined) {
        throw new Error(`No live Claude session for thread ${threadId}.`);
      }
      await session.stopTask(taskId);
    },

    async readThread(threadId) {
      const session = sessions.get(threadId);
      if (session === undefined) {
        // A thread whose session is gone has no provider-side items to
        // reconcile; an empty snapshot is the truthful answer (§4.1).
        return { threadId, turns: [] } satisfies ThreadSnapshot;
      }
      return session.readThread();
    },

    /**
     * §E6: a resumed thread replays nothing onto the message stream, so its
     * timeline is rebuilt from the provider's own transcript instead. Pure —
     * the reading happened in `readThread`.
     */
    projectHistory(snapshot) {
      return projectClaudeHistory(snapshot, { clock: context.clock, ids: context.ids });
    },

    async rollbackThread(threadId, numTurns, target) {
      if (!Number.isInteger(numTurns) || numTurns < 1) {
        throw new Error("numTurns must be an integer >= 1.");
      }
      const session = await ensureSession(threadId);
      const start = starts.get(threadId);
      if (start === undefined) {
        throw new Error(`No Claude session has been started for thread ${threadId}.`);
      }
      // Phase 1: everything that can refuse runs BEFORE anything is torn down
      // or written (§5.5 step 2). A misaligned fork is a hard error here. With
      // a `target` the cut is its turn id, never the count (`planRollbackById`).
      const plan = await session.planRollback(numTurns, target);

      await session.stop("Rewinding the conversation.");
      // A rewind never touches the thread's goal (goals §4.4), so the forked
      // session compares the transcript it resumes with the goal the stopped
      // one last reported — a cut before the `/goal` ends it (§6.1.5).
      await startSession({
        ...start.input,
        knownGoal: session.trackedGoal,
        requireResume: plan.cursor !== undefined,
        resumeCursor: plan.cursor,
        prefetchHistory: false
      });
      const next = sessions.get(threadId);
      if (next === undefined) {
        throw new Error("The Claude session could not be restarted after the rewind.");
      }
      next.seedTurns(plan.retainedTurns);
      return next.session;
    },

    /**
     * Thread lineage (spec 2026-10-14 §6): the SDK's `forkSession`, cut by
     * turn id (`fork.ts`). A live source session's own cursor wins over the
     * persisted one — Claude's moves with every assistant message — and its
     * compaction record decides whether the cut is still reachable. The fork
     * is written under the source's config dir, the home the child runs in.
     */
    async forkConversation(input) {
      const live = sessions.get(input.sourceThreadId);
      const cursor =
        (live?.isAlive === true ? live.currentCursor() : undefined) ??
        readClaudeResumeCursor(input.sourceResumeCursor, input.sourceThreadId);
      if (cursor === undefined) {
        throw new Error(CLAUDE_FORK_EMPTY_HISTORY);
      }
      const resumeCursor = await forkClaudeConversation({
        history: historyFor(input.sourceThreadId, input.home, input.cwd),
        cursor,
        threadId: input.threadId,
        cwd: input.cwd,
        firstRemovedTurnId: input.cut.firstRemovedTurnId,
        preservedUuids:
          live?.isAlive === true ? live.normalizer.preservedMessageUuids : undefined
      });
      return { resumeCursor };
    },

    listSessions() {
      return [...sessions.values()].map((session) => session.session);
    },

    hasSession(threadId) {
      return sessions.get(threadId)?.isAlive === true;
    },

    wantsSessionRestart(threadId) {
      return sessions.get(threadId)?.wantsRestart === true;
    },

    backgroundTaskLive(threadId, taskId) {
      const session = sessions.get(threadId);
      // The CLI that ran it is gone: so is every shell and agent it ran.
      if (session === undefined || !session.isAlive) return false;
      return session.normalizer.backgroundTaskLive(taskId);
    },

    async stopSession(threadId) {
      await sessions.get(threadId)?.stop();
    },

    stopAll,

    refreshSnapshot,

    pendingSnapshot: pendingClaudeSnapshot,

    get events(): AsyncIterable<RuntimeEvent> {
      return events;
    }
  };

  return adapter;
}

export { CLAUDE_REF_IDS, CLAUDE_CAPABILITIES };
/** §3.2 layer one — the pending seed the snapshot registry reads at construction. */
export { pendingClaudeSnapshot } from "./probe.ts";
