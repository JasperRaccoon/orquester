/**
 * Agent host — the Codex adapter.
 *
 * Ported from T3 Code (MIT):
 * `apps/server/src/provider/Layers/CodexAdapter.ts`,
 * `apps/server/src/provider/Layers/CodexSessionRuntime.ts`,
 * `apps/server/src/provider/Layers/CodexProvider.ts`,
 * `packages/effect-codex-app-server/src/{protocol,client}.ts`.
 *
 * One `codex app-server` child per thread, speaking hand-written NDJSON
 * JSON-RPC over stdio (`protocol.ts`) typed by the bindings generated from the
 * installed CLI (`_generated/`). Everything protocol-shaped lives in the
 * sibling modules; this file is the `AgentAdapter` surface and the per-thread
 * bookkeeping around it.
 */

import { homedir } from "node:os";
import { isAbsolute, join } from "node:path";

import type {
  AgentAdapterId,
  ApprovalDecision,
  ProviderSession,
  ProviderSnapshot,
  ThreadSnapshot
} from "@orquester/api/agent-chat";

import {
  McpAppSessionUnavailableError,
  type AdapterContext,
  type AdapterFactory,
  type AdapterMcpApps,
  type AgentAdapter,
  type ApprovalResponseOptions,
  type GoalCommandOptions,
  type GoalCommandResult,
  type HostGoalCommand,
  type RollbackTarget,
  type SendTurnInput,
  type SendTurnResult,
  type StartSessionInput
} from "../../adapter.ts";
import { AGENT_HOST_DEADLINES, withDeadline } from "../../support/deadline.ts";
import { describeExit, spawnProviderChild } from "../../support/spawn.ts";
import { CODEX_ADAPTER_CAPABILITIES } from "./capabilities.ts";
import { AsyncEventQueue } from "./event-queue.ts";
import { projectCodexHistory } from "./history.ts";
import { CODEX_FORK_NO_THREAD, codexThreadIdOf, forkCodexThread } from "./fork.ts";
import { CodexPeer } from "./protocol.ts";
import {
  MINIMUM_CODEX_VERSION,
  meetsMinimumVersion,
  pendingCodexSnapshot,
  probeCodex,
  uninstalledCodexSnapshot
} from "./probe.ts";
import {
  codexAutoCompactConfig,
  readCodexContextWindows,
  withCodexAutoCompact,
  type CodexContextWindow
} from "./context-windows.ts";
import { issueSessionToolsGrant, launchHomeKey } from "../../session-tools/index.ts";
import { CODEX_SESSION_TOOLS_TOKEN_ENV } from "./session-tools.ts";
import { CodexSession } from "./session.ts";
// boxes:
import { codexBoxSessionPieces, launchCodexInBox } from "./box-launch.ts";
import { requireBoxes } from "../../boxes/index.ts";
import { codexProfileLaunch, type CodexProfileLaunch } from "./profile.ts";
import { loadProfileManifest } from "../profile-manifest.ts";
import { McpAppSnapshotStore } from "../mcp-app-capture.ts";
import type { RuntimeEventDraft } from "./normalise.ts";
import type { RuntimeEvent } from "@orquester/api/agent-chat";

const CODEX_ADAPTER_ID: AgentAdapterId = "codex";
/** The registry id whose resolved bin this adapter launches. */
const CODEX_REF_ID = "codex";

/** Providers snapshots are re-probed in the background on this cadence. */
const SNAPSHOT_TTL_MS = 5 * 60_000;

export const createCodexAdapter: AdapterFactory = async (
  context: AdapterContext
): Promise<AgentAdapter> => {
  const events = new AsyncEventQueue<RuntimeEvent>({
    onDrop: (dropped) => {
      context.logger.warn("codex: dropped runtime events under backpressure", { dropped });
    }
  });
  const sessions = new Map<string, CodexSession>();
  /**
   * Every session stop in flight, so `stopAll` waits for all of them. The
   * host's teardown calls it twice: the abort listener below takes the session
   * map and starts every stop, and `main.ts`'s own call, right after, finds the
   * map empty; closing the stream then would drop the rows those stops write.
   */
  const stopping = new Set<Promise<void>>();
  const track = (stop: Promise<void>): Promise<void> => {
    stopping.add(stop);
    const forget = (): void => {
      stopping.delete(stop);
    };
    void stop.then(forget, forget);
    return stop;
  };

  let cachedSnapshot: ProviderSnapshot | null = null;
  let cachedSnapshotAt = 0;
  /** Keyed by probe key, so probes for different cwds do not share a result. */
  const inFlightSnapshots = new Map<string, Promise<ProviderSnapshot>>();
  /** At most 16 cwds per provider, oldest evicted. */
  const probedCwds: string[] = [];

  const stamp = (threadId: string, draft: RuntimeEventDraft): RuntimeEvent => {
    return {
      ...draft,
      eventId: context.ids.eventId(),
      threadId,
      createdAt: context.clock.nowIso()
    } as RuntimeEvent;
  };

  const emitFor =
    (threadId: string) =>
    (draft: RuntimeEventDraft): void => {
      events.push(stamp(threadId, draft));
    };

  /**
   * Resolved on every use, never once at construction: the host outlives an
   * install from Settings → Agents, and a bin captured when the host started
   * left every later probe reporting "not found" for a CLI that was there.
   */
  const requireBin = async (): Promise<string> => {
    const bin = await context.resolveBin(CODEX_REF_ID);
    if (bin === null) {
      throw new Error(
        "codex is not installed on this host. Install it from Settings → Agents, then try again."
      );
    }
    return bin;
  };

  /**
   * The minimum-version gate. **Refuses rather than degrades**: an
   * out-of-range CLI is refused with the required version in the message
   * rather than started and allowed to fail on the first unrecognised frame.
   * A version the CLI answers unreadably counts as unsupported; a probe that
   * failed read none, so the refusal is the probe's own error.
   */
  const assertVersionSupported = async (): Promise<void> => {
    const snapshot = await getSnapshot();
    if (!snapshot.installed) {
      throw new Error(snapshot.message ?? "codex is not installed on this host.");
    }
    if (snapshot.version === null && probeFailed(snapshot)) {
      throw new Error(`codex could not be checked on this host: ${snapshot.message ?? "the probe failed"}`);
    }
    if (!meetsMinimumVersion(snapshot.version, MINIMUM_CODEX_VERSION)) {
      throw new Error(
        `codex ${snapshot.version ?? "(version unreadable)"} is below the required ${MINIMUM_CODEX_VERSION}. Update it from Settings → Agents.`
      );
    }
  };

  /** Each model's context windows, off the last catalogue that could be read (`context-windows.ts`). */
  let contextWindows: ReadonlyMap<string, CodexContextWindow> = new Map();

  /**
   * Run one short-lived `codex app-server` for a probe.
   *
   * Probes NEVER authenticate and NEVER open a real session: the child
   * is handshaken, read from, and killed.
   */
  const runProbe = async (cwd?: string, home?: StartSessionInput["home"]): Promise<ProviderSnapshot> => {
    const nowIso = context.clock.nowIso();
    const bin = await context.resolveBin(CODEX_REF_ID);
    if (bin === null) {
      return uninstalledCodexSnapshot(nowIso, "codex was not found on the session PATH.");
    }

    const env = context.buildEnv({ threadId: "codex-probe", home: home ?? probeHome() });
    const child = spawnProviderChild({
      command: bin,
      args: ["app-server"],
      env,
      cwd: cwd ?? context.tmpDir()
    });
    let peer: CodexPeer | null = null;
    const ended = new AbortController();
    try {
      peer = new CodexPeer({
        stdin: child.stdin,
        stdout: child.stdout,
        handlers: {
          onRequest: () => Promise.reject(new Error("probe answers no server requests")),
          onNotification: () => {},
          onUnknownFrame: () => {},
          onMalformedLine: () => {}
        }
      });
      // stderr is drained but never surfaced from a probe: a probe's noise is
      // not a session's problem.
      child.stderr.resume();

      const activePeer = peer;
      // A child that dies before it answers fails the probe NOW. Nothing else
      // closes a probe's transport, so `initialize` waited out the whole
      // handshake window — a ref'd timer (`support/deadline.ts`) that held the
      // process for 30 s after the child was gone.
      void child.exited.then((reason) => {
        activePeer.close(`probe child ${describeExit(reason)}`);
      });
      // Read beside the probe: a failure keeps the last catalogue and costs the probe nothing.
      const readingWindows = readCodexContextWindows({ bin, env, cwd: context.tmpDir(), signal: ended.signal }).then(
        (windows) => {
          if (windows.size > 0) contextWindows = windows;
        },
        (error: unknown) => {
          if (ended.signal.aborted) return;
          context.logger.warn(
            "codex probe: context windows unavailable",
            error instanceof Error ? error.message : String(error)
          );
        }
      );
      const initialize = await withDeadline(
        () =>
          activePeer.request("initialize", {
            clientInfo: { name: "orquester", title: "Orquester", version: "1" },
            capabilities: { experimentalApi: true, requestAttestation: false }
          }),
        { label: "codex probe initialize", timeoutMs: AGENT_HOST_DEADLINES.handshakeMs }
      );
      activePeer.notify("initialized");

      const snapshot = await probeCodex({
        peer: activePeer,
        initialize,
        ...(cwd !== undefined ? { cwd } : {}),
        nowIso,
        onWarning: (message, detail) => {
          context.logger.warn(message, detail);
        }
      });
      await readingWindows;
      return { ...snapshot, models: withCodexAutoCompact(snapshot.models, contextWindows) };
    } catch (error) {
      return {
        ...uninstalledCodexSnapshot(nowIso),
        installed: true,
        status: "error",
        message: error instanceof Error ? error.message : String(error)
      };
    } finally {
      ended.abort();
      peer?.close("probe finished");
      await child.kill();
    }
  };

  /**
   * Refreshes are serialised by a single in-flight promise so two clients
   * opening Settings cannot run two probes, and an identical configuration
   * short-circuits to the cache.
   */
  const getSnapshot = async (
    options: { cwd?: string; force?: boolean; home?: StartSessionInput["home"] } = {}
  ): Promise<ProviderSnapshot> => {
    const fresh =
      cachedSnapshot !== null &&
      Date.now() - cachedSnapshotAt < SNAPSHOT_TTL_MS &&
      options.force !== true;
    const cwdAlreadyProbed =
      options.cwd === undefined ||
      cachedSnapshot?.workspaceSnapshots?.some((entry) => entry.cwd === options.cwd) === true;
    if (fresh && cwdAlreadyProbed && cachedSnapshot !== null) {
      return cachedSnapshot;
    }
    // Coalesce by the PROBE KEY, not globally: a Settings-wide probe and a
    // per-project one issued together must not hand one caller the other's
    // snapshot, or the per-cwd overlay is silently absent for that call.
    // `force` is part of the key so an explicit refresh is
    // never served by a passive probe already in flight.
    const key = `${options.cwd ?? ""}\u0000${options.force === true ? "force" : ""}\u0000${options.home?.path ?? ""}`;
    const running = inFlightSnapshots.get(key);
    if (running !== undefined) {
      return running;
    }
    const probe = (async () => {
      try {
        const next = await runProbe(options.cwd, options.home);
        cachedSnapshot = mergeSnapshot(cachedSnapshot, next, probedCwds);
        // A failed probe is never fresh: the next caller that needs an answer probes again.
        cachedSnapshotAt = probeFailed(next) ? 0 : Date.now();
        return cachedSnapshot;
      } finally {
        inFlightSnapshots.delete(key);
      }
    })();
    inFlightSnapshots.set(key, probe);
    return probe;
  };

  const probeHome = (): StartSessionInput["home"] => ({
    kind: "system",
    path: defaultCodexHome()
  });

  const requireSession = (threadId: string): CodexSession => {
    const session = sessions.get(threadId);
    if (session === undefined) {
      throw new Error(`codex: no live session for thread ${threadId}`);
    }
    return session;
  };

  /**
   * Lazy recovery: a crashed, OOM-killed or restarted session is
   * indistinguishable from a fresh one, so a thread with no live session is
   * not an error the host sees here — the host's ensure-session step starts
   * one from the persisted cursor BEFORE calling, and a session that died
   * mid-flight is reported rather than silently restarted without one.
   */
  const requireLiveSession = (threadId: string): CodexSession => {
    const session = sessions.get(threadId);
    if (session === undefined || !session.isLive) {
      throw new Error(
        `codex: thread ${threadId} has no live session; start one from the persisted cursor first`
      );
    }
    return session;
  };

  /**
   * MCP Apps' model context, per thread and app, in this
   * host's memory: what each app last told the agent, sent with every turn of
   * the thread (Codex resends an entry only when it changed). A revert drops
   * the thread's — the app it came from may be gone with the turns. A host
   * restart forgets it; an app sends it again when it next updates.
   */
  const appContexts = new Map<string, Map<string, string>>();
  /** Every session's stored app snapshots, so an unchanged document is stored once per thread. */
  const mcpAppSnapshots = new McpAppSnapshotStore();

  /** A thread's live session for an app's request; never started here. */
  const appSession = (threadId: string): CodexSession => {
    const session = sessions.get(threadId);
    if (session === undefined || !session.isLive) {
      throw new McpAppSessionUnavailableError();
    }
    return session;
  };

  const mcpApps: AdapterMcpApps = {
    modelContext: true,
    listTools: async (threadId, server) => await appSession(threadId).mcpListTools(server),
    callTool: async (threadId, input) => await appSession(threadId).mcpCallTool(input),
    readResource: async (threadId, input) => await appSession(threadId).mcpReadResource(input),
    setModelContext(threadId, key, context) {
      const entries = appContexts.get(threadId) ?? new Map<string, string>();
      if (context === null || context.text.trim() === "") {
        entries.delete(key);
      } else {
        // Named by its server and tool, so the agent knows which app said it.
        entries.delete(key);
        entries.set(key, `MCP app ${context.server}/${context.tool} (${key}):\n${context.text}`);
        // Bounded: the newest apps of a thread win.
        while (entries.size > MAX_APP_CONTEXTS_PER_THREAD) {
          const oldest = entries.keys().next().value;
          if (oldest === undefined) break;
          entries.delete(oldest);
        }
      }
      if (entries.size === 0) {
        appContexts.delete(threadId);
      } else {
        appContexts.set(threadId, entries);
      }
    }
  };

  const startSession = async (input: StartSessionInput): Promise<ProviderSession> => {
    // One live session per thread: stop whatever the thread still holds before
    // starting, so a resume cursor is never advanced by two processes.
    const existing = sessions.get(input.threadId);
    if (existing !== undefined) {
      await track(existing.stop());
      sessions.delete(input.threadId);
    }
    // boxes: a box thread's CLI is the box's, gated there (`box-launch.ts`).
    if (input.box === undefined) await assertVersionSupported();

    // An Agent Profile thread runs in its prepared home, whatever home the
    // launch names; a manifest that does not read fails the start (`ProfileLaunchError`).
    const profileSection = await loadProfileManifest(input, "codex");
    const profileHome = profileSection !== null ? input.profile?.preparedDir : undefined;
    const codexHome = profileHome ?? resolveCodexHome(input.home.path);
    // boxes: sync, then the box's codex — before any credential is issued.
    const boxLaunch =
      input.box !== undefined
        ? await launchCodexInBox(context, { ...input, box: input.box }, codexHome)
        : undefined;
    // A fresh credential per `codex app-server`
    // launch, in the child's env only (`session-tools.ts`); this issue revokes
    // the thread's previous one, and the session revokes this one when its
    // child exits.
    const bin = boxLaunch?.bin ?? (await requireBin());
    const tools = await issueSessionToolsGrant(context, input.threadId, {
      agent: "codex",
      home: launchHomeKey(input.home),
      project: input.projectPath ?? input.cwd
    });
    const grant = tools.grant;
    const env = context.buildEnv({
      threadId: input.threadId,
      home: codexHome !== null ? { ...input.home, path: codexHome } : input.home,
      ...(grant !== undefined ? { extraEnv: { [CODEX_SESSION_TOOLS_TOKEN_ENV]: grant.token } } : {})
    });
    let profile: CodexProfileLaunch | undefined;
    if (profileSection !== null && profileHome !== undefined) {
      env.CODEX_HOME = profileHome;
      try {
        profile = await codexProfileLaunch(profileHome, profileSection, env.HOME);
      } catch (error) {
        grant?.revoke();
        await boxLaunch?.close();
        throw error;
      }
    }
    // boxes: the box env, cwd, home and profile, and the session tools behind the bridge.
    let box: Awaited<ReturnType<typeof codexBoxSessionPieces>> | undefined;
    if (boxLaunch !== undefined) {
      try {
        box = await codexBoxSessionPieces({
          launch: boxLaunch,
          hostEnv: env,
          cwd: input.cwd,
          codexHome,
          profile,
          grant: grant !== undefined ? { url: grant.url, token: grant.token } : undefined
        });
      } catch (error) {
        grant?.revoke();
        await boxLaunch.close();
        throw error;
      }
    }
    const pieces = box ?? { env, cwd: input.cwd, codexHome: codexHome ?? undefined, profile };
    const autoCompactAt = input.autoCompactLimits?.[input.modelSelection.model];
    const session = new CodexSession({
      // boxes: attachments are copied into the box and named by their box path.
      context: boxLaunch !== undefined ? boxLaunch.adapterContext(context) : context,
      threadId: input.threadId,
      cwd: pieces.cwd,
      codexHome: pieces.codexHome,
      bin,
      env: pieces.env,
      profile: pieces.profile,
      ...(boxLaunch !== undefined && box !== undefined
        ? { box: { launch: boxLaunch, envUnset: box.envUnset, ...(codexHome !== null ? { hostCodexHome: codexHome } : {}) } }
        : {}),
      ...(grant !== undefined
        ? {
            sessionTools: {
              url: grant.url,
              instructions: grant.prepared.instructions,
              deny: grant.prepared.deny,
              names: grant.prepared.names,
              revoke: grant.revoke,
              ...(box?.bridge !== undefined ? { bridge: box.bridge } : {})
            }
          }
        : // No grant: no tools, but the thread's MCP denials still apply.
          { deniedMcpServers: tools.prepared?.deny ?? [] }),
      runtimeMode: input.runtimeMode,
      modelSelection: input.modelSelection,
      ...(autoCompactAt !== undefined
        ? { autoCompact: codexAutoCompactConfig(autoCompactAt, contextWindows.get(input.modelSelection.model)) }
        : {}),
      ...(input.resumeCursor !== undefined ? { resumeCursor: input.resumeCursor } : {}),
      ...(input.requireResume ? { requireResume: true } : {}),
      // The fold's goal, so only a real change is a row,
      // and whether this start is an account switch that must carry it.
      ...(input.knownGoal !== undefined ? { knownGoal: input.knownGoal } : {}),
      ...(input.carryGoal === true ? { carryGoal: true } : {}),
      emit: emitFor(input.threadId),
      appContext: () => appContexts.get(input.threadId) ?? new Map<string, string>(),
      mcpAppSnapshots,
      onClosed: () => {
        if (sessions.get(input.threadId) === session) {
          sessions.delete(input.threadId);
        }
        // boxes: the session's bridge registrations go with it.
        void boxLaunch?.close();
      }
    });
    sessions.set(input.threadId, session);
    try {
      const summary = await session.start();
      // Refresh the per-cwd overlay off the session start, forked so it
      // never delays the turn.
      if (boxLaunch === undefined) void getSnapshot({ cwd: input.cwd }).catch(() => {});
      return summary;
    } catch (error) {
      await session.stop().catch(() => {});
      grant?.revoke();
      sessions.delete(input.threadId);
      await boxLaunch?.close();
      throw error;
    }
  };

  const adapter: AgentAdapter = {
    id: CODEX_ADAPTER_ID,
    capabilities: CODEX_ADAPTER_CAPABILITIES,
    events,

    startSession,

    async sendTurn(input: SendTurnInput): Promise<SendTurnResult> {
      const session = requireLiveSession(input.threadId);
      const result = await session.sendTurn({
        input: input.input,
        attachments: input.attachments,
        ...(input.modelSelection !== undefined ? { modelSelection: input.modelSelection } : {}),
        interactionMode: input.interactionMode,
        ...(input.continuation !== undefined ? { continuation: input.continuation } : {})
      });
      return { turnId: result.turnId, resumeCursor: result.resumeCursor };
    },

    async interruptTurn(threadId: string, turnId?: string): Promise<void> {
      // The user's Stop (and the host's watchdog): an active goal is paused
      // first, or Codex starts its next continuation the moment this turn
      // settles.
      await sessions.get(threadId)?.interruptTurn(turnId, { pauseGoal: true });
    },

    /**
     * A host-parsed `/goal …`. The session is required
     * exactly as `sendTurn` requires it: the host's ensure-session step runs
     * first, and a thread with none is refused — as a rejection, never a
     * synchronous throw — and never started here.
     */
    async goalCommand(
      threadId: string,
      command: HostGoalCommand,
      options?: GoalCommandOptions
    ): Promise<GoalCommandResult> {
      return requireLiveSession(threadId).goalCommand(command, options);
    },

    respondToApproval(
      threadId: string,
      requestId: string,
      decision: ApprovalDecision,
      // A redirect declines as any decline does (`decline`, so the turn goes on): the approval
      // reply takes no reason, and the host's steer that follows carries the user's message.
      _options?: ApprovalResponseOptions
    ): Promise<void> {
      sessions.get(threadId)?.respondToApproval(requestId, decision);
      return Promise.resolve();
    },

    respondToUserInput(
      threadId: string,
      requestId: string,
      answers: Record<string, unknown>
    ): Promise<void> {
      sessions.get(threadId)?.respondToUserInput(requestId, answers);
      return Promise.resolve();
    },

    async compact(threadId: string): Promise<void> {
      await requireSession(threadId).compact();
    },

    async sessionCatalog(threadId: string) {
      return sessions.get(threadId)?.catalog() ?? null;
    },

    readThread(threadId: string): Promise<ThreadSnapshot> {
      return requireSession(threadId).readThread();
    },

    rollbackThread(
      threadId: string,
      numTurns: number,
      target?: RollbackTarget
    ): Promise<ProviderSession | void> {
      appContexts.delete(threadId);
      return requireSession(threadId).rollbackThread(numTurns, target);
    },

    /**
     * The timeline for a resumed thread. Stamped here, as
     * every other event is, so the ids and clock come from the one seam a test
     * can make deterministic.
     */
    projectHistory(snapshot: ThreadSnapshot): RuntimeEvent[] {
      return projectCodexHistory(snapshot).map((draft) => stamp(snapshot.threadId, draft));
    },

    /**
     * Thread lineage: `thread/fork` through the last
     * kept turn, inclusive, on a short-lived app-server under the source's
     * `CODEX_HOME` (`fork.ts`). A live source session is only read — its
     * provider thread wins over the persisted cursor — never stopped.
     */
    async forkConversation(input) {
      if (input.box === undefined) await assertVersionSupported();
      const sourceCodexThreadId =
        codexThreadIdOf(sessions.get(input.sourceThreadId)?.summary().resumeCursor) ??
        codexThreadIdOf(input.sourceResumeCursor);
      const lastTurnId = input.cut.retainedTurnIds.at(-1);
      if (sourceCodexThreadId === null || lastTurnId === undefined) {
        throw new Error(CODEX_FORK_NO_THREAD);
      }
      // A profile child is forked in its prepared home, where it will run;
      // the shared `sessions/` lets that home read the source's rollout.
      const profileHome = (await loadProfileManifest(input, "codex")) !== null ? input.profile?.preparedDir : undefined;
      const codexHome = profileHome ?? resolveCodexHome(input.home.path);
      const env = context.buildEnv({
        threadId: input.sourceThreadId,
        home: codexHome !== null ? { ...input.home, path: codexHome } : input.home
      });
      if (profileHome !== undefined) env.CODEX_HOME = profileHome;
      if (input.box !== undefined) {
        // boxes: the source's rollout lives in its box — the short-lived app-server runs there.
        const launch = await requireBoxes(context).launch({
          threadId: input.threadId,
          agent: "codex",
          box: input.box,
          home: input.home,
          cwd: input.cwd,
          ...(input.profile !== undefined ? { profile: input.profile } : {}),
          sync: false,
          signal: context.signal
        });
        try {
          const boxEnv = launch.env(env);
          if (codexHome !== null) boxEnv.env.CODEX_HOME = launch.toBox(codexHome);
          const forkedId = await forkCodexThread({
            bin: launch.bin,
            env: boxEnv.env,
            cwd: launch.toBox(input.cwd),
            sourceCodexThreadId,
            lastTurnId,
            logger: context.logger,
            spawn: launch.spawnFn(boxEnv.unset)
          });
          return { resumeCursor: { threadId: forkedId } };
        } finally {
          await launch.close();
        }
      }
      const forkedId = await forkCodexThread({
        bin: await requireBin(),
        env,
        cwd: input.cwd,
        sourceCodexThreadId,
        lastTurnId,
        logger: context.logger
      });
      return { resumeCursor: { threadId: forkedId } };
    },

    listSessions(): ProviderSession[] {
      return [...sessions.values()].map((session) => session.summary());
    },

    hasSession(threadId: string): boolean {
      return sessions.get(threadId)?.isLive === true;
    },

    async stopSession(threadId: string): Promise<void> {
      const session = sessions.get(threadId);
      if (session === undefined) {
        return;
      }
      sessions.delete(threadId);
      await track(session.stop());
    },

    /**
     * Stop every session, wait for EVERY stop in flight — this call's, an
     * earlier call's, a restart's — and only then end the stream, so no row a
     * stop writes is pushed at a closed queue. A stop that fails is ignored,
     * as before: the stream still ends.
     */
    async stopAll(): Promise<void> {
      const live = [...sessions.values()];
      sessions.clear();
      for (const session of live) {
        void track(session.stop());
      }
      try {
        await Promise.allSettled([...stopping]);
      } finally {
        events.close();
      }
    },

    refreshSnapshot(input?: { cwd?: string; home?: StartSessionInput["home"] }): Promise<ProviderSnapshot> {
      // `home` is the account the snapshot describes (the default managed account, from the
      // registry); without it the probe reads the host's own login.
      return getSnapshot({
        ...(input?.cwd !== undefined ? { cwd: input.cwd } : {}),
        ...(input?.home !== undefined ? { home: input.home } : {}),
        force: true
      });
    },

    pendingSnapshot: pendingCodexSnapshot,

    mcpApps
  };

  // Honour host shutdown: every child is owned by its session's scope, and
  // stopping the host closes every scope.
  context.signal.addEventListener(
    "abort",
    () => {
      void adapter.stopAll();
    },
    { once: true }
  );

  return adapter;
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/**
 * `CODEX_HOME` is **tilde-expanded here**: `child_process.spawn` does
 * not shell-expand env values, so `CODEX_HOME=~/.codex_work` reaches codex
 * verbatim and it errors that the path does not exist.
 */
function resolveCodexHome(path: string | undefined): string | null {
  if (path === undefined || path.length === 0) {
    return null;
  }
  if (path === "~") {
    return homedir();
  }
  if (path.startsWith("~/")) {
    return join(homedir(), path.slice(2));
  }
  return isAbsolute(path) ? path : null;
}

function defaultCodexHome(): string {
  return join(homedir(), ".codex");
}

/** An installed CLI whose probe ended before it answered: its version was never read. */
function probeFailed(snapshot: ProviderSnapshot): boolean {
  return snapshot.installed && snapshot.status === "error";
}

/**
 * A probe that comes back empty NEVER blanks a non-empty cached list, a failed
 * one keeps the version the last good one read, and at most 16 cwds are
 * retained per provider, oldest evicted.
 */
function mergeSnapshot(
  previous: ProviderSnapshot | null,
  next: ProviderSnapshot,
  probedCwds: string[]
): ProviderSnapshot {
  const merged: ProviderSnapshot = {
    ...next,
    version: probeFailed(next) ? (previous?.version ?? null) : next.version,
    models: next.models.length > 0 ? next.models : (previous?.models ?? []),
    slashCommands:
      next.slashCommands.length > 0 ? next.slashCommands : (previous?.slashCommands ?? []),
    skills: next.skills.length > 0 ? next.skills : (previous?.skills ?? [])
  };

  const overlays = new Map<string, NonNullable<ProviderSnapshot["workspaceSnapshots"]>[number]>();
  for (const entry of previous?.workspaceSnapshots ?? []) {
    overlays.set(entry.cwd, entry);
  }
  for (const entry of next.workspaceSnapshots ?? []) {
    const existing = overlays.get(entry.cwd);
    overlays.set(entry.cwd, {
      ...entry,
      skills: entry.skills.length > 0 ? entry.skills : (existing?.skills ?? []),
      slashCommands:
        entry.slashCommands.length > 0 ? entry.slashCommands : (existing?.slashCommands ?? [])
    });
    const index = probedCwds.indexOf(entry.cwd);
    if (index !== -1) {
      probedCwds.splice(index, 1);
    }
    probedCwds.push(entry.cwd);
  }
  while (probedCwds.length > MAX_WORKSPACE_SNAPSHOTS) {
    const evicted = probedCwds.shift();
    if (evicted !== undefined) {
      overlays.delete(evicted);
    }
  }
  if (overlays.size > 0) {
    merged.workspaceSnapshots = [...overlays.values()];
  }
  return merged;
}

/** The apps whose model context one thread keeps for its next turn. */
const MAX_APP_CONTEXTS_PER_THREAD = 16;

/** *T3: `apps/server/src/provider/Layers/ProviderRegistry.ts:80-100`.* */
const MAX_WORKSPACE_SNAPSHOTS = 16;

/** Layer one — the pending seed the snapshot registry reads at construction. */
export { pendingCodexSnapshot } from "./probe.ts";
