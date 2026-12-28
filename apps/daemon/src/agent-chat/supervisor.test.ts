import { strict as assert } from "node:assert";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
  AGENT_HOST_CAPABILITIES,
  AGENT_HOST_PROTOCOL_VERSION,
  AGENT_HOST_SERVICE_SESSION,
  AGENT_HOST_UPDATE_GRACE_MS,
  agentHostSupports,
  type AgentHostHealthResponse
} from "../agent-host/host-protocol.ts";
import {
  AgentHostSupervisor,
  BACKGROUND_END_GRACE_MS,
  PENDING_WAKE_DRAIN_CAP_MS,
  buildAgentHostEnv,
  legacyGoalTurnOf,
  type LegacyGoalTurn,
  type ProbeOutcome,
  type SupervisorTmux
} from "./supervisor.ts";

// The boot-adoption state machine, against a fake host. No process is
// ever spawned: every side effect is injected, because this package may not
// launch a daemon or a host at all.

interface Harness {
  supervisor: AgentHostSupervisor;
  /** Queue of probe answers; the last one repeats. */
  probes: ProbeOutcome[];
  spawns: Array<{ killFirst: boolean }>;
  stopRequests: number;
  tokenPath: string;
  /** Advance the injected clock past a backoff window. */
  advance(ms: number): void;
  /** Flip to make the next spawn throw, as a real tmux failure does. */
  spawnThrows: boolean;
  /** Overrides the queued probe answer when it returns something. */
  probeHook?: () => ProbeOutcome | undefined;
  /** Ordered record of probe / kill / spawn. */
  order: string[];
  /** The token file's content at the moment the new session was created. */
  tokenAtSpawn: string | null;
  tokenAtKill: string | null;
  /** How many times `onProvidersRevision` fired. */
  providerRevisions: number;
  /**
   * How many `hasServiceSession` polls after the stop request the fake host's
   * PROCESS takes to exit (its tmux session ends with it). `null` = never.
   */
  hostExitsAfterPolls: number | null;
  /** Whether the service session still existed at the moment it was killed. */
  killedSessionWasAlive: boolean | null;
  /** Agent goals: `POST /goals/hold` requests that reached the fake host. */
  holdRequests: number;
  /**
   * What the fake host answers a hold request; absent = holds nothing. May
   * throw synchronously or reject, as a failed request does.
   */
  holdHook?: () => Promise<readonly string[] | null>;
  /** legacy handover: what the fake host's snapshot says of a thread's running turn (absent = unreadable). */
  legacyTurns: Record<string, LegacyGoalTurn>;
  /** What the daemon's own tab records name as each thread's adapter (absent = unknown). */
  threadAdapters: Record<string, string>;
  /** Every thread whose session the supervisor stopped. */
  sessionStops: string[];
  /** Makes the next session stops throw, as a failed request does. */
  sessionStopThrows: boolean;
  /** Every `POST /goals/resume-sessions` body, and what the fake host answers. */
  resumeCalls: string[][];
  resumeHook?: (threadIds: readonly string[]) => Promise<readonly string[] | null>;
  /** Every line the supervisor logged, joined. */
  logs: string[];
  /** The injected clock, read. */
  now(): number;
  cleanup(): Promise<void>;
}

const healthy = (
  overrides: Partial<{
    version: number;
    active: string[];
    instance: string;
    providersRevision: number;
    codeStamp: string | null;
    /** Threads with live background work (a subagent fleet, a background shell). */
    background: string[];
    /** `AgentHostHealthResponse.capabilities`; omitted, as an older host does. */
    capabilities: AgentHostHealthResponse["capabilities"];
    /** Pending wakes; omitted, as a host from before the field does. */
    pendingWakes: NonNullable<AgentHostHealthResponse["pendingWakes"]>;
    /** Live background tasks, itemised; omitted, as an older host does. */
    backgroundTasks: NonNullable<AgentHostHealthResponse["backgroundTasks"]>;
  }> = {}
): ProbeOutcome => ({
  ok: true,
  health: {
    ok: true,
    protocolVersion: overrides.version ?? AGENT_HOST_PROTOCOL_VERSION,
    hostInstanceId: overrides.instance ?? "host-1",
    liveThreadIds: [],
    activeTurnThreadIds: overrides.active ?? [],
    ...(overrides.background === undefined
      ? {}
      : { backgroundWorkThreadIds: overrides.background }),
    pid: 4242,
    startedAt: "2026-09-21T00:00:00.000Z",
    ...(overrides.codeStamp === undefined ? {} : { codeStamp: overrides.codeStamp }),
    ...(overrides.providersRevision === undefined
      ? {}
      : { providersRevision: overrides.providersRevision }),
    ...(overrides.capabilities === undefined ? {} : { capabilities: overrides.capabilities }),
    ...(overrides.pendingWakes === undefined ? {} : { pendingWakes: overrides.pendingWakes }),
    ...(overrides.backgroundTasks === undefined ? {} : { backgroundTasks: overrides.backgroundTasks })
  }
});

/**
 * Reality for a version-mismatch restart: the old host keeps answering the
 * mismatched version (it is the same process) until the replacement is
 * spawned, and the replacement answers the current version. A fixed queue
 * cannot model that, because the supervisor now probes more than once.
 */
function mismatchUntilReplaced(h: Harness, active: string[] = []): () => ProbeOutcome | undefined {
  return () =>
    h.spawns.length === 0
      ? healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, active })
      : healthy({ instance: "host-2" });
}

async function makeHarness(
  probes: ProbeOutcome[],
  opts: {
    tmux?: boolean;
    seedToken?: string;
    spawnThrows?: boolean;
    codeStamp?: string | null;
    /** The daemon's own liveness view (`SupervisorAdapters.backgroundWorkThreadIds`). */
    daemonBackground?: () => readonly string[] | null;
    /** The machine's load per CPU (`SupervisorAdapters.loadPerCpu`). */
    loadPerCpu?: () => number;
    /** `SupervisorOptions.pendingWakeCapMs`. */
    pendingWakeCapMs?: number;
  } = {}
): Promise<Harness> {
  const dir = await mkdtemp(join(tmpdir(), "orq-agent-host-"));
  const tokenPath = join(dir, "agent-host.token");
  if (opts.seedToken) {
    await writeFile(tokenPath, `${opts.seedToken}\n`, { mode: 0o600 });
  }
  let clock = 1_000_000;
  const harness: Harness = {
    probes: [...probes],
    spawns: [],
    stopRequests: 0,
    tokenPath,
    supervisor: null as unknown as AgentHostSupervisor,
    spawnThrows: opts.spawnThrows === true,
    order: [],
    tokenAtSpawn: null,
    tokenAtKill: null,
    providerRevisions: 0,
    hostExitsAfterPolls: null,
    killedSessionWasAlive: null,
    holdRequests: 0,
    legacyTurns: {},
    threadAdapters: {},
    sessionStops: [],
    sessionStopThrows: false,
    resumeCalls: [],
    logs: [],
    now: () => clock,
    advance: (ms) => {
      clock += ms;
    },
    cleanup: () => rm(dir, { recursive: true, force: true })
  };
  let sessionExists = opts.tmux === true && opts.seedToken !== undefined;
  // Record whether the kill-first branch actually ran, rather than hardcoding
  // `false`: that branch is the one that produces the duplicate-session throw.
  let killedSinceSpawn = false;
  const tmux: SupervisorTmux | null =
    opts.tmux === false
      ? null
      : {
          hasServiceSession: async (name) => {
            if (name !== AGENT_HOST_SERVICE_SESSION) return false;
            // After a stop request the fake host takes N polls to exit, and its
            // session ends with the process — the real teardown's shape.
            if (sessionExists && harness.stopRequests > 0 && harness.hostExitsAfterPolls !== null) {
              if (harness.hostExitsAfterPolls <= 0) sessionExists = false;
              else harness.hostExitsAfterPolls -= 1;
            }
            return sessionExists;
          },
          listServiceSessions: async () => (sessionExists ? [AGENT_HOST_SERVICE_SESSION] : []),
          killServiceSession: async () => {
            harness.tokenAtKill = await readFile(tokenPath, "utf8").then((raw) => raw.trim(), () => null);
            harness.killedSessionWasAlive = sessionExists;
            sessionExists = false;
            killedSinceSpawn = true;
            harness.order.push("kill");
          },
          newServiceSession: async () => {
            if (harness.spawnThrows) throw new Error("duplicate session: orqsvc-agent-host");
            sessionExists = true;
            harness.tokenAtSpawn = await readFile(tokenPath, "utf8").then(
              (raw) => raw.trim(),
              () => null
            );
            harness.order.push("spawn");
            harness.spawns.push({ killFirst: killedSinceSpawn });
            killedSinceSpawn = false;
          }
        };
  harness.supervisor = new AgentHostSupervisor({
    appdir: dir,
    tokenPath,
    cwd: dir,
    env: {},
    nodeBin: "/usr/bin/node",
    ...(opts.codeStamp === undefined ? {} : { codeStamp: opts.codeStamp }),
    ...(opts.pendingWakeCapMs === undefined ? {} : { pendingWakeCapMs: opts.pendingWakeCapMs }),
    adapters: {
      probe: async () => {
        const hooked = harness.probeHook?.();
        if (hooked) return hooked;
        return harness.probes.length > 1 ? harness.probes.shift()! : harness.probes[0];
      },
      onProvidersRevision: () => {
        harness.providerRevisions++;
      },
      ...(opts.daemonBackground ? { backgroundWorkThreadIds: opts.daemonBackground } : {}),
      ...(opts.loadPerCpu ? { loadPerCpu: opts.loadPerCpu } : {}),
      logger: {
        log: (...a) => harness.logs.push(a.join(" ")),
        warn: (...a) => harness.logs.push(a.join(" ")),
        error: (...a) => harness.logs.push(a.join(" "))
      },
      requestStop: async () => {
        harness.stopRequests++;
      },
      // Not `async`: a hook that throws synchronously must reach the
      // supervisor as a synchronous throw.
      requestHoldGoals: () => {
        harness.holdRequests++;
        return harness.holdHook ? harness.holdHook() : Promise.resolve([]);
      },
      inspectLegacyGoalTurn: async (threadId) => {
        return harness.legacyTurns[threadId] ?? null;
      },
      threadAdapter: (threadId) => harness.threadAdapters[threadId] ?? null,
      stopThreadSession: async (threadId) => {
        if (harness.sessionStopThrows) throw new Error("agent host answered 503 to the session stop");
        harness.sessionStops.push(threadId);
        harness.order.push(`stop-session:${threadId}`);
      },
      resumeGoalSessions: (threadIds) => {
        harness.resumeCalls.push([...threadIds]);
        harness.order.push("resume-sessions");
        return harness.resumeHook ? harness.resumeHook(threadIds) : Promise.resolve([...threadIds]);
      },
      tmux,
      spawnDirect: () => {
        if (harness.spawnThrows) throw new Error("spawn failed");
        harness.spawns.push({ killFirst: killedSinceSpawn });
        killedSinceSpawn = false;
        return { kill: () => undefined, pid: 9191 };
      },
      // An injected clock: the readiness deadline and the respawn backoff are
      // both real windows, and a test must never wait on one.
      now: () => clock,
      sleep: async (ms) => {
        clock += ms;
      }
    }
  });
  return harness;
}

test("case 2: healthy + same protocol version adopts without spawning", async () => {
  const h = await makeHarness([healthy()], { seedToken: "tok" });
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "healthy");
  assert.equal(h.spawns.length, 0, "an adopted host is never respawned");
  assert.equal(h.supervisor.hostTokens()[0], "tok", "a live host's token must keep working");
  assert.equal(h.supervisor.status().hostInstanceId, "host-1");
  await h.cleanup();
});

test("case 3: a version mismatch adopts first, then restarts once drained", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  h.probeHook = mismatchUntilReplaced(h);
  await h.supervisor.init();
  assert.equal(h.stopRequests, 1, "the old host writes its continuation markers first");
  assert.equal(h.spawns.length, 1, "a replacement is spawned");
  assert.equal(h.supervisor.status().state, "healthy");
  assert.equal(h.supervisor.status().pendingVersionRestart, false);
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  await h.cleanup();
});

test("case 3, updateAfterBoot: init returns with the old host adopted; the update runs as the next step", async () => {
  // The daemon's transports start listening when init() returns: they must not wait for the
  // replacement host (6–9 s on a VPS) — the old host serves until the update right after.
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  h.probeHook = mismatchUntilReplaced(h);
  await h.supervisor.init({ updateAfterBoot: true });
  assert.equal(h.spawns.length, 0, "no replacement was started inside the boot");
  assert.equal(h.stopRequests, 0, "the old host was not stopped inside the boot");
  assert.equal(h.supervisor.status().state, "healthy");
  assert.equal(h.supervisor.status().hostInstanceId, "host-1", "the old host serves meanwhile");
  assert.equal(h.supervisor.status().pendingVersionRestart, true);
  // The health tick is queued behind the update, so it returns once the update is done.
  await h.supervisor.checkHealth();
  assert.equal(h.stopRequests, 1);
  assert.equal(h.spawns.length, 1, "the replacement was started right after the boot");
  assert.equal(h.supervisor.status().pendingVersionRestart, false);
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  await h.cleanup();
});

test("case 3: a moved CODE stamp is a drain-restart too, not only a protocol bump", async () => {
  // A deploy that changes only host code used to leave the surviving host on
  // the old code for as long as it lived (the protocol version was the only
  // signal). The old host reports the commit it started from; the daemon
  // knows its own.
  const h = await makeHarness([], { seedToken: "tok", tmux: true, codeStamp: "b".repeat(40) });
  h.probeHook = () =>
    h.spawns.length === 0
      ? healthy({ codeStamp: "a".repeat(40) })
      : healthy({ instance: "host-2", codeStamp: "b".repeat(40) });
  await h.supervisor.init();
  assert.equal(h.stopRequests, 1, "the old host writes its continuation markers first");
  assert.equal(h.spawns.length, 1, "a replacement is spawned");
  assert.equal(h.supervisor.status().pendingVersionRestart, false);
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  await h.cleanup();
});

test("the same code stamp, or an unknown one on either side, adopts without restarting", async () => {
  const same = await makeHarness([healthy({ codeStamp: "a".repeat(40) })], {
    seedToken: "tok",
    tmux: true,
    codeStamp: "a".repeat(40)
  });
  await same.supervisor.init();
  assert.equal(same.spawns.length, 0);
  assert.equal(same.supervisor.status().pendingVersionRestart, false);
  await same.cleanup();

  const unknownHost = await makeHarness([healthy({ codeStamp: null })], {
    seedToken: "tok",
    tmux: true,
    codeStamp: "a".repeat(40)
  });
  await unknownHost.supervisor.init();
  assert.equal(unknownHost.spawns.length, 0, "an older host that reports nothing is not restarted");
  await unknownHost.cleanup();

  const unknownDaemon = await makeHarness([healthy({ codeStamp: "a".repeat(40) })], {
    seedToken: "tok",
    tmux: true,
    codeStamp: null
  });
  await unknownDaemon.supervisor.init();
  assert.equal(unknownDaemon.spawns.length, 0, "a daemon outside a checkout never restarts on it");
  await unknownDaemon.cleanup();
});

test("case 3: a version mismatch with an ACTIVE turn adopts and waits", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  h.probeHook = mismatchUntilReplaced(h, ["thread-1"]);
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "healthy", "the in-flight turn keeps running");
  assert.equal(h.spawns.length, 0, "no restart while a thread has an active turn");
  assert.equal(h.supervisor.status().pendingVersionRestart, true);
  await h.cleanup();
});

test("a restart deferred for 6 h warns, then once per 6 h — never per tick", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  h.probeHook = mismatchUntilReplaced(h, ["thread-1"]);
  await h.supervisor.init();
  const warnings = () => h.logs.filter((line) => line.startsWith("agent host restart pending"));
  const tick = async (ms: number) => {
    h.advance(ms);
    await h.supervisor.checkHealth();
  };
  for (let i = 0; i < 23; i += 1) {
    await tick(15 * 60_000);
  }
  assert.deepEqual(warnings(), [], "under 6 h: the deferral line alone");
  await tick(15 * 60_000);
  assert.equal(warnings().length, 1);
  for (let i = 0; i < 20; i += 1) await tick(15_000);
  assert.equal(warnings().length, 1, "not repeated on every tick");
  await tick(6 * 3_600_000);
  assert.equal(warnings().length, 2, "repeated once the next 6 h have passed");
  assert.equal(h.spawns.length, 0, "and still never restarted under a running turn");
  await h.cleanup();
});

test("case 4: a token rejection from a process that is not ours is FOREIGN — never killed", async () => {
  const h = await makeHarness([{ ok: false, reachable: true, rejected: true }], {
    seedToken: "tok",
    tmux: false
  });
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "foreign");
  assert.equal(h.spawns.length, 0, "a foreign listener is never killed or replaced");
  await h.cleanup();
});

test("a token rejection from OUR OWN service session is a stale token, not a stranger", async () => {
  // Ownership is verified by the tmux service-session name, which a foreign
  // process cannot be in; this is the lost-token-file recovery path.
  const h = await makeHarness([{ ok: false, reachable: true, rejected: true }, healthy()], {
    seedToken: "tok",
    tmux: true
  });
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "healthy");
  assert.equal(h.spawns.length, 1);
  assert.notEqual(h.supervisor.hostTokens()[0], "tok", "a fresh token is minted for the new host");
  await h.cleanup();
});

test("case 5: nothing answers → spawn and poll READINESS", async () => {
  const h = await makeHarness([{ ok: false, reachable: false }, healthy()], { tmux: true });
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "healthy");
  assert.equal(h.spawns.length, 1);
  assert.equal(h.spawns[0].killFirst, false, "a fresh start never kills an unrelated session");
  const token = (await readFile(h.tokenPath, "utf8")).trim();
  assert.equal(h.supervisor.hostTokens()[0], token);
  assert.ok(token.length >= 32);
  await h.cleanup();
});

test("a host that never reaches readiness leaves the supervisor stopped, not healthy", async () => {
  const h = await makeHarness([{ ok: false, reachable: false }], { tmux: true });
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "stopped");
  assert.equal(h.supervisor.isHealthy(), false);
  await h.cleanup();
});

test("a replacement that becomes ready after its deadline is adopted without another restart", async () => {
  const h = await makeHarness([], {
    seedToken: "tok",
    tmux: true,
    codeStamp: "b".repeat(40)
  });
  let replacementReady = false;
  h.hostExitsAfterPolls = 0;
  h.probeHook = () => {
    if (h.spawns.length === 0) {
      return healthy({ codeStamp: "a".repeat(40) });
    }
    return replacementReady
      ? healthy({ instance: "host-2", codeStamp: "b".repeat(40) })
      : { ok: false, reachable: true, rejected: false };
  };

  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "stopped", "the initial readiness deadline elapsed");
  assert.equal(h.spawns.length, 1);

  replacementReady = true;
  await h.supervisor.checkHealth();

  assert.equal(h.supervisor.status().state, "healthy");
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  assert.equal(h.spawns.length, 1, "the now-ready replacement is adopted, not killed and respawned");
  await h.cleanup();
});

test("health supervision respawns a dead host and latches error after the cap", async () => {
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: true });
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "healthy");
  h.probes = [{ ok: false, reachable: false }];
  // Each respawn attempt now needs 2 misses.
  for (let i = 0; i < 15; i++) {
    h.advance(120_000); // past the bounded backoff window
    await h.supervisor.checkHealth();
  }
  assert.equal(h.supervisor.status().state, "error");
  // Once latched, supervision stops hammering the host.
  const spawnsAtLatch = h.spawns.length;
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, spawnsAtLatch);
  // The last one can still finish booting late, and is adopted then.
  h.probes = [healthy({ instance: "host-2" })];
  await h.supervisor.checkHealth();
  assert.equal(h.supervisor.status().state, "healthy");
  assert.equal(h.spawns.length, spawnsAtLatch);
  await h.cleanup();
});

test("a restart whose replacement could not be spawned is retried on the health tick", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true, spawnThrows: true });
  h.hostExitsAfterPolls = 0;
  h.probeHook = () => {
    if (h.stopRequests === 0) return healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1 });
    return h.spawns.length === 0 ? { ok: false, reachable: false } : healthy({ instance: "host-2" });
  };
  await h.supervisor.init();
  assert.equal(h.stopRequests, 1, "the old host is gone");
  assert.equal(h.supervisor.status().state, "stopped");
  assert.match(String(h.supervisor.status().reason), /spawn failed/);

  h.spawnThrows = false;
  await h.supervisor.checkHealth(); // miss 1 of 2
  await h.supervisor.checkHealth();
  assert.equal(h.supervisor.status().state, "healthy");
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  await h.cleanup();
});

test("a manual restart out of a latched error starts the respawn attempts over", async () => {
  const h = await makeHarness([{ ok: false, reachable: false }], { tmux: true, spawnThrows: true });
  await h.supervisor.init();
  for (let i = 0; i < 6; i++) {
    h.advance(120_000);
    await h.supervisor.checkHealth();
  }
  assert.equal(h.supervisor.status().state, "error");

  assert.equal(await h.supervisor.restartNow(), null);
  for (let i = 0; i < 5; i++) {
    h.advance(120_000);
    await h.supervisor.checkHealth();
    assert.equal(h.supervisor.status().state, "stopped", "attempts are left");
  }
  h.advance(120_000);
  await h.supervisor.checkHealth();
  assert.equal(h.supervisor.status().state, "error");
  await h.cleanup();
});

test("a changed hostInstanceId is observable (a restart is not a reconnect)", async () => {
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: true });
  await h.supervisor.init();
  h.probes = [healthy({ instance: "host-9" })];
  await h.supervisor.checkHealth();
  assert.equal(h.supervisor.status().hostInstanceId, "host-9");
  await h.cleanup();
});

test("the host pid is in the kill guard's protected set", async () => {
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: true });
  await h.supervisor.init();
  assert.deepEqual(h.supervisor.protectedPids(), [4242]);
  await h.cleanup();
});

test("the no-tmux fallback spawns a direct child and protects its pid", async () => {
  const h = await makeHarness([{ ok: false, reachable: false }, healthy()], { tmux: false });
  await h.supervisor.init();
  assert.equal(h.spawns.length, 1);
  assert.ok(h.supervisor.protectedPids().includes(9191));
  await h.cleanup();
});

test("a throwing tmux spawn NEVER rejects out of checkHealth (it would kill the daemon)", async () => {
  // `checkHealth` runs unawaited on a 15 s interval, and an unhandled rejection
  // exits Node. "duplicate session: orqsvc-agent-host" is the common trigger: a
  // kill racing the respawn.
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: true });
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "healthy");

  const rejections: unknown[] = [];
  const onRejection = (reason: unknown): void => {
    rejections.push(reason);
  };
  process.on("unhandledRejection", onRejection);
  try {
    h.probes = [{ ok: false, reachable: false }];
    h.spawnThrows = true;
    h.advance(120_000);
    await h.supervisor.checkHealth(); // miss 1 of 2 — no spawn yet
    h.advance(120_000);
    // Exactly how the interval calls it — the returned promise is discarded.
    void h.supervisor.checkHealth();
    // Let the microtask queue and one macrotask turn drain, which is when an
    // unhandled rejection would be reported.
    await new Promise((resolve) => setImmediate(resolve));
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(rejections, [], "a spawn failure must never reject out of checkHealth");
  } finally {
    process.off("unhandledRejection", onRejection);
  }
  // The `void`ed call is still in flight; a second call queues behind it, so
  // awaiting that proves the first settled — no sleeping on a guess.
  h.advance(120_000);
  await h.supervisor.checkHealth();
  // And it stays RETRYABLE — not latched — so the next tick tries again.
  assert.equal(h.supervisor.status().state, "stopped");
  assert.match(String(h.supervisor.status().reason), /spawn failed/);
  h.spawnThrows = false;
  h.probes = [healthy({ instance: "host-2" })];
  h.advance(120_000);
  await h.supervisor.checkHealth();
  assert.equal(h.supervisor.status().state, "healthy");
  await h.cleanup();
});

test("a spawn that throws during boot adoption leaves the supervisor retryable", async () => {
  const h = await makeHarness([{ ok: false, reachable: false }], { tmux: true, spawnThrows: true });
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "stopped");
  assert.equal(h.supervisor.isHealthy(), false);
  await h.cleanup();
});

test("a leftover service session is killed before the respawn", async () => {
  // The branch that produces the duplicate-session throw above; the harness
  // used to hardcode `killFirst: false`, so it was never exercised.
  const h = await makeHarness([{ ok: false, reachable: false }, healthy()], {
    seedToken: "tok",
    tmux: true
  });
  await h.supervisor.init();
  assert.equal(h.spawns.length, 1);
  assert.equal(h.spawns[0].killFirst, true, "a wedged host must not hold the socket");
  await h.cleanup();
});

test("the drain-restart re-probes: a stale 'no active turn' never kills a live turn", async () => {
  // `handleTurnSettled` fires on ANY thread's turn settling, so the cached
  // health can be up to a 15 s interval old: probe at T shows no active turn,
  // thread A starts one at T+2 s, thread B settles at T+4 s — and the stale
  // empty list would kill the host with A's turn live.
  const h = await makeHarness([healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1 })], {
    seedToken: "tok",
    tmux: true
  });
  await h.supervisor.init();
  // Boot adopted with an empty list; the host is busy NOW.
  h.probes = [healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, active: ["thread-A"] })];
  const spawnsAfterInit = h.spawns.length;
  h.supervisor.handleTurnSettled();
  // `checkHealth` queues behind the fire-and-forget transition, so awaiting it
  // proves that transition finished — no sleeping on a guess.
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, spawnsAfterInit, "a fresh probe showed a live turn — no restart");
  assert.equal(h.supervisor.status().pendingVersionRestart, true, "the restart is still owed");
  await h.cleanup();
});

test("one missed probe does NOT kill a healthy-but-busy host", async () => {
  // A host whose event loop is blocked past the 5 s probe timeout — a large
  // cold fold, a big readThread — looks exactly like a dead one. Restarting on
  // the first miss takes down every live turn.
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: true });
  await h.supervisor.init();
  h.probes = [{ ok: false, reachable: false }];
  h.advance(120_000);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 0, "the first miss is not evidence of death");
  h.advance(120_000);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 1, "two consecutive misses do restart it");
  await h.cleanup();
});

test("a busy host gets MORE patience before it is killed", async () => {
  const h = await makeHarness([healthy({ active: ["thread-A"] })], { seedToken: "tok", tmux: true });
  await h.supervisor.init();
  h.probes = [{ ok: false, reachable: false }];
  for (let i = 0; i < 2; i++) {
    h.advance(120_000);
    await h.supervisor.checkHealth();
  }
  assert.equal(h.spawns.length, 0, "the last good health reported an active turn");
  for (let i = 2; i < 4; i++) {
    h.advance(120_000);
    await h.supervisor.checkHealth();
  }
  assert.equal(h.spawns.length, 1);
  await h.cleanup();
});

test("a single answered probe clears the missed-probe streak", async () => {
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: true });
  await h.supervisor.init();
  h.probes = [{ ok: false, reachable: false }];
  h.advance(120_000);
  await h.supervisor.checkHealth();
  h.probes = [healthy()];
  h.advance(120_000);
  await h.supervisor.checkHealth();
  h.probes = [{ ok: false, reachable: false }];
  h.advance(120_000);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 0, "the streak restarted, so this is miss 1 of 2");
  await h.cleanup();
});

test("a silent host whose process is alive on a saturated box is starved, not dead — it is not restarted", async () => {
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: true, loadPerCpu: () => 15 });
  await h.supervisor.init();
  h.probes = [{ ok: false, reachable: false }];
  for (let i = 0; i < 6; i++) {
    h.advance(15_000);
    await h.supervisor.checkHealth();
  }
  assert.equal(h.spawns.length, 0, "the host was alive and the box saturated");
  assert.equal(h.supervisor.status().state, "healthy");
  assert.ok(h.logs.some((line) => line.includes("not restarting a starved host")));
  h.probes = [healthy()];
  h.advance(15_000);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 0, "it answered once the load let it");
  await h.cleanup();
});

test("a starved host is restarted anyway once its patience runs out", async () => {
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: true, loadPerCpu: () => 15 });
  await h.supervisor.init();
  h.probes = [{ ok: false, reachable: false }];
  h.advance(15_000);
  await h.supervisor.checkHealth();
  h.advance(15_000);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 0);
  h.advance(10 * 60_000);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 1, "a wedged host on a busy box still recovers");
  await h.cleanup();
});

test("a saturated box does not shield a host whose process is gone", async () => {
  // No tmux and no direct child of ours: nothing says the host is alive.
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: false, loadPerCpu: () => 15 });
  await h.supervisor.init();
  h.probes = [{ ok: false, reachable: false }];
  h.advance(15_000);
  await h.supervisor.checkHealth();
  h.advance(15_000);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 1);
  await h.cleanup();
});

test("the old host is given a grace window to EXIT before its session is killed — a closed socket is not enough", async () => {
  // `/stop` answers once the continuation markers are written; the teardown
  // that follows closes the SOCKET FIRST and only then stops the provider
  // children (settle the turn, close every live task `stopped`, then
  // `session.exited`). Killing the tmux session the moment the socket went
  // quiet cut that teardown short — owner incident 2026-09-23: one "Task
  // stopped" row landed out of five, the other threads got nothing, and the
  // roster kept reading "running" for subagents that were already dead. The
  // supervisor therefore waits for the PROCESS: the service session ends when
  // its command exits.
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  h.hostExitsAfterPolls = 3;
  h.probeHook = () => {
    if (h.spawns.length > 0) return healthy({ instance: "host-2" });
    if (h.stopRequests === 0) return healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1 });
    // The socket is already closed: that is the first step of the teardown.
    return { ok: false, reachable: false };
  };
  await h.supervisor.init();
  assert.equal(h.stopRequests, 1);
  assert.equal(h.killedSessionWasAlive, false, "the kill came only after the session had ended");
  assert.equal(h.spawns.length, 1);
  await h.cleanup();
});

test("the grace window is bounded — a host that never exits is killed anyway", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  // Always answers healthy and its session never ends: it never exits.
  h.probeHook = () =>
    h.spawns.length === 0
      ? healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1 })
      : healthy({ instance: "host-2" });
  await h.supervisor.init();
  assert.equal(h.spawns.length, 1, "the bounded grace lapsed and the restart proceeded");
  assert.equal(h.killedSessionWasAlive, true, "the wedged host was killed with its session alive");
  await h.cleanup();
});

test("case 3: live BACKGROUND work blocks the drain exactly like an active turn", async () => {
  // A subagent fleet or a background shell keeps running inside the provider
  // process after the turn that launched it settled (the host's liveness
  // registry). The deploy of 2026-09-23 restarted the host the moment
  // the parent's turn settled and killed five subagents mid-work; the CLI
  // reported every one as "didn't finish before the previous session ended"
  // on the next message, and nothing had warned the user in between.
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  let background: string[] = ["thread-1"];
  h.probeHook = () =>
    h.spawns.length === 0
      ? healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, background, pendingWakes: [] })
      : healthy({ instance: "host-2" });
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "healthy", "the fleet keeps running");
  assert.equal(h.spawns.length, 0, "no restart while a thread has live background work");
  assert.equal(h.supervisor.status().pendingVersionRestart, true);
  // A turn settling somewhere does not open the window: the fresh probe still
  // shows the work.
  h.supervisor.handleTurnSettled();
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 0);
  // The fleet finishes: the next health tick hands over.
  background = [];
  await h.supervisor.checkHealth();
  assert.equal(h.stopRequests, 1, "the old host writes its continuation markers");
  assert.equal(h.spawns.length, 1);
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  await h.cleanup();
});

test("an older host that omits the background field is still held by the daemon's own liveness view", async () => {
  // The host a deploy replaces predates `backgroundWorkThreadIds`. The
  // daemon's summary poll already reads each thread's
  // `backgroundLiveness`, so the very next deploy after this fix must not
  // kill a fleet either.
  let daemonBackground: string[] = ["thread-1"];
  const h = await makeHarness([], {
    seedToken: "tok",
    tmux: true,
    daemonBackground: () => daemonBackground
  });
  h.probeHook = mismatchUntilReplaced(h);
  await h.supervisor.init();
  assert.equal(h.spawns.length, 0, "the daemon's own view blocks the drain");
  assert.equal(h.supervisor.status().pendingVersionRestart, true);
  daemonBackground = [];
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 0, "such a host cannot say whether a wake is pending: it gets the grace");
  h.advance(BACKGROUND_END_GRACE_MS);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 1, "the fleet finished and the grace ran out; the next tick hands over");
  await h.cleanup();
});

test("an older host is held while the daemon's view is still UNKNOWN — boot adoption runs before the first poll", async () => {
  // `init()` adopts and evaluates the drain before `AgentChatSummaryService`
  // has polled once. For a host that reports no background field, an empty
  // daemon view would read as "nothing running" and the very deploy shipping
  // this rule would still kill a fleet.
  let daemonView: readonly string[] | null = null;
  const h = await makeHarness([], { seedToken: "tok", tmux: true, daemonBackground: () => daemonView });
  h.probeHook = mismatchUntilReplaced(h);
  await h.supervisor.init();
  assert.equal(h.spawns.length, 0, "unknown is not 'none'");
  assert.equal(h.supervisor.status().pendingVersionRestart, true);
  daemonView = [];
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 1, "the first poll round found nothing running; hand over");
  await h.cleanup();
});

test("a host that reports the background field itself is never held by an unknown daemon view", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true, daemonBackground: () => null });
  h.probeHook = () =>
    h.spawns.length === 0
      ? healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, background: [] })
      : healthy({ instance: "host-2" });
  await h.supervisor.init();
  assert.equal(h.spawns.length, 1, "the host's own report is authoritative");
  await h.cleanup();
});

test("a host with only background work gets the same extra patience as a busy one", async () => {
  const h = await makeHarness([healthy({ background: ["thread-A"] })], {
    seedToken: "tok",
    tmux: true
  });
  await h.supervisor.init();
  h.probes = [{ ok: false, reachable: false }];
  for (let i = 0; i < 2; i++) {
    h.advance(120_000);
    await h.supervisor.checkHealth();
  }
  assert.equal(h.spawns.length, 0, "the last good health reported live background work");
  for (let i = 2; i < 4; i++) {
    h.advance(120_000);
    await h.supervisor.checkHealth();
  }
  assert.equal(h.spawns.length, 1);
  await h.cleanup();
});

// Agent goals: a continuing Codex goal starts its next turn within
// milliseconds of the last, so a deploy's drain used to wait out the whole
// goal — possibly hours. While the drain is blocked the supervisor asks the
// host to hold its continuing goals between two turns, and keeps asking: the
// hold is a lease the host drops once the asking stops.

test("agent goals: every blocked drain evaluation asks the host to hold its continuing goals", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  let active: string[] = ["thread-G"];
  let background: string[] = ["thread-F"];
  h.probeHook = () =>
    h.spawns.length === 0
      ? healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, active, background, pendingWakes: [] })
      : healthy({ instance: "host-2" });
  await h.supervisor.init();
  assert.equal(h.holdRequests, 1, "boot adoption's own evaluation asks at once");
  // A fleet in another tab blocks the drain too; whether goals are all that is
  // in the way is the host's call, so the daemon asks whatever the blocker.
  await h.supervisor.checkHealth();
  assert.equal(h.holdRequests, 2, "the 15 s health tick renews the lease");
  background = [];
  h.supervisor.handleTurnSettled();
  // Queued behind the settled turn's transition: awaiting it proves both ran.
  await h.supervisor.checkHealth();
  assert.equal(h.holdRequests, 4, "a settled turn, or ended background work, renews it too");
  assert.equal(h.spawns.length, 0, "nothing was cut while the drain was blocked");
  // The held goal's running turn settles and no next one starts: drained.
  active = [];
  h.supervisor.handleTurnSettled();
  await h.supervisor.checkHealth();
  assert.equal(h.stopRequests, 1, "the drain went ahead");
  assert.equal(h.spawns.length, 1);
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  assert.equal(h.holdRequests, 4, "a drained host is restarted, never asked to hold");
  await h.cleanup();
});

test("agent goals: no hold is asked for without a deploy waiting, or on a drained host", async () => {
  // Busy, but nothing is waiting on it.
  const idle = await makeHarness([healthy({ active: ["thread-G"] })], { seedToken: "tok", tmux: true });
  await idle.supervisor.init();
  await idle.supervisor.checkHealth();
  idle.supervisor.handleTurnSettled();
  await idle.supervisor.checkHealth();
  assert.equal(idle.holdRequests, 0, "no version restart is pending");
  await idle.cleanup();

  // A deploy is waiting on a host that is already drained: the restart goes ahead.
  const drained = await makeHarness([], { seedToken: "tok", tmux: true });
  drained.probeHook = mismatchUntilReplaced(drained);
  await drained.supervisor.init();
  assert.equal(drained.spawns.length, 1);
  assert.equal(drained.holdRequests, 0);
  await drained.cleanup();
});

test("agent goals: a manual restart never asks for a hold, even with a deploy's restart pending", async () => {
  // `POST /api/agent-host/stop` restarts at once; the host's `/stop` writes the
  // resume marks that carry a continuing goal across it.
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  h.probeHook = mismatchUntilReplaced(h, ["thread-G"]);
  await h.supervisor.init();
  assert.equal(h.holdRequests, 1, "the blocked boot evaluation asked");
  await h.supervisor.restartNow();
  assert.equal(h.stopRequests, 1);
  assert.equal(h.spawns.length, 1);
  assert.equal(h.holdRequests, 1, "the manual restart itself asked nothing");
  await h.cleanup();
});

test("agent goals: a failing hold request never stops the drain, and never prevents a later restart", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  let active: string[] = ["thread-G"];
  h.probeHook = () =>
    h.spawns.length === 0
      ? healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, active })
      : healthy({ instance: "host-2" });
  let answer: () => Promise<readonly string[] | null> = () =>
    Promise.reject(new Error("agent host request timed out"));
  h.holdHook = () => answer();
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "healthy", "a failed hold never fails boot adoption");
  await h.supervisor.checkHealth();
  h.supervisor.handleTurnSettled();
  await h.supervisor.checkHealth();
  assert.equal(h.holdRequests, 4, "every blocked evaluation still asks");

  // Synchronous failures have the same nonblocking policy as rejected promises.
  answer = () => { throw new Error("agent host answered 503 to the goal hold"); };
  await h.supervisor.checkHealth();
  assert.equal(h.supervisor.status().state, "healthy");

  // The goal's turn settles with the hold still failing: the drain goes ahead.
  active = [];
  await h.supervisor.checkHealth();
  assert.equal(h.stopRequests, 1);
  assert.equal(h.spawns.length, 1);
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  await h.cleanup();
});

test("agent goals: a host that predates the route is not asked again, but another instance is", async () => {
  // The deploy that ships the goal hold finds a host without the route: its
  // route-miss 404 reads `null`, and that deploy waits as it always did.
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  let instance = "host-1";
  h.probeHook = () =>
    healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, active: ["thread-G"], instance });
  let answer: readonly string[] | null = null;
  h.holdHook = async () => answer;
  await h.supervisor.init();
  await h.supervisor.checkHealth();
  h.supervisor.handleTurnSettled();
  await h.supervisor.checkHealth();
  assert.equal(h.holdRequests, 1, "asked once, then remembered");
  // Another instance — adopted in place, still stale, still busy — may know it.
  instance = "host-1b";
  answer = ["thread-G"];
  await h.supervisor.checkHealth();
  assert.equal(h.holdRequests, 2);
  await h.cleanup();
});

test("agent goals: boot adoption never waits for the hold — the daemon listens while the host answers", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  h.probeHook = () => healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, active: ["thread-G"] });
  let answer!: (held: readonly string[]) => void;
  h.holdHook = () =>
    new Promise((resolve) => {
      answer = resolve;
    });
  await h.supervisor.init();
  assert.equal(h.supervisor.status().state, "healthy", "adopted with the hold still unanswered");
  assert.equal(h.holdRequests, 1, "the request went out");
  // While it is in flight, evaluations ask nothing new: one request at a time.
  await h.supervisor.checkHealth();
  h.supervisor.handleTurnSettled();
  await h.supervisor.checkHealth();
  assert.equal(h.holdRequests, 1, "never a second request beside the first");
  answer(["thread-G"]);
  await new Promise<void>((resolve) => setImmediate(resolve));
  await h.supervisor.checkHealth();
  assert.equal(h.holdRequests, 2, "the next evaluation renews it");
  await h.cleanup();
});

test("agent goals: a restart may overtake a hold in flight, and stays healthy after its late answer", async () => {
  // The host keeps a hold's mark when a stop overtakes it (orchestrator
  // `holdGoal`), so the restart never waits for the answer.
  for (const late of ["answer", "failure"] as const) {
    const h = await makeHarness([], { seedToken: "tok", tmux: true });
    let active: string[] = ["thread-G"];
    h.probeHook = () =>
      h.spawns.length === 0
        ? healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, active })
        : healthy({ instance: "host-2" });
    let settle!: () => void;
    h.holdHook = () =>
      new Promise((resolve, reject) => {
        settle = () => (late === "answer" ? resolve(["thread-G"]) : reject(new Error("socket closed")));
      });
    await h.supervisor.init();
    active = [];
    h.supervisor.handleTurnSettled();
    await h.supervisor.checkHealth();
    assert.equal(h.stopRequests, 1, `${late}: the drained host is restarted with the hold unanswered`);
    assert.equal(h.supervisor.status().hostInstanceId, "host-2");
    settle();
    await new Promise<void>((resolve) => setImmediate(resolve));
    await h.supervisor.checkHealth();
    assert.equal(h.supervisor.status().hostInstanceId, "host-2");
    assert.equal(h.supervisor.status().state, "healthy");
    await h.cleanup();
  }
});

// ---------------------------------------------------------------------------
// a host from before the goal hold
// ---------------------------------------------------------------------------

/**
 * The deploy that ships the goal hold finds a host without the hold route (its 404
 * reads `null`) whose drain `threads` block, each running a Codex goal's turn.
 */
async function legacyGoalHost(threads: string[]): Promise<{ h: Harness; setActive(ids: string[]): void }> {
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  let active = [...threads];
  // As the host does: a stopped session's turn settles at once.
  h.probeHook = () =>
    h.spawns.length === 0
      ? healthy({
          version: AGENT_HOST_PROTOCOL_VERSION + 1,
          active: active.filter((id) => !h.sessionStops.includes(id)),
          background: []
        })
      : healthy({ instance: "host-2", background: [] });
  h.holdHook = async () => null;
  await h.supervisor.init();
  await new Promise<void>((resolve) => setImmediate(resolve));
  return {
    h,
    setActive: (ids) => {
      active = [...ids];
    }
  };
}

/** A Codex goal's continuation, started `ageMs` ago on the harness clock. */
let legacyTurnSeq = 0;
const goalTurn = (h: Harness, ageMs: number): LegacyGoalTurn => ({
  goalLoop: true,
  turnId: `turn-${(legacyTurnSeq += 1)}`,
  startedAt: h.now() - ageMs
});

test("an older host: a Codex goal loop is stopped at its turn boundary, and the next host resumes its session", async () => {
  const { h, setActive } = await legacyGoalHost(["thread-G"]);
  assert.equal(h.sessionStops.length, 0, "boot adoption only learns the host predates the hold");
  // The goal's turn is mid-way: left to finish.
  h.legacyTurns["thread-G"] = goalTurn(h, 46_000);
  await h.supervisor.checkHealth();
  assert.deepEqual(h.sessionStops, [], "a turn mid-way keeps running");
  // It settles and Codex starts the next at once: the settled turn's own
  // evaluation stops it seconds into it. That stop settles the goal's turn, so
  // the evaluation queued behind it (the health tick) finds the host drained
  // and replaces it — then hands the new host the stopped session.
  h.legacyTurns["thread-G"] = goalTurn(h, 2_000);
  h.supervisor.handleTurnSettled();
  await h.supervisor.checkHealth();
  assert.deepEqual(h.sessionStops, ["thread-G"]);
  assert.ok(
    h.order.indexOf("stop-session:thread-G") < h.order.lastIndexOf("spawn"),
    "the session stop came first"
  );
  assert.equal(h.stopRequests, 1);
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  assert.deepEqual(h.resumeCalls, [["thread-G"]]);
  assert.ok(
    h.order.indexOf("resume-sessions") > h.order.lastIndexOf("spawn"),
    "on the replacement, never the old host"
  );
  assert.deepEqual(h.sessionStops, ["thread-G"], "never stopped twice");
  await h.supervisor.checkHealth();
  assert.deepEqual(h.resumeCalls, [["thread-G"]], "handed over once");
  setActive([]);
  await h.cleanup();
});

test("an older host: two goal loops are each stopped at their OWN boundary", async () => {
  const { h, setActive } = await legacyGoalHost(["thread-A", "thread-B"]);
  h.legacyTurns["thread-A"] = goalTurn(h, 1_000);
  h.legacyTurns["thread-B"] = goalTurn(h, 135_000);
  await h.supervisor.checkHealth();
  assert.deepEqual(h.sessionStops, ["thread-A"], "B is mid-turn");
  setActive(["thread-B"]);
  h.legacyTurns["thread-B"] = goalTurn(h, 500);
  h.supervisor.handleTurnSettled();
  await h.supervisor.checkHealth();
  assert.deepEqual(h.sessionStops, ["thread-A", "thread-B"]);
  setActive([]);
  await h.supervisor.checkHealth();
  assert.deepEqual(h.resumeCalls, [["thread-A", "thread-B"]]);
  await h.cleanup();
});

test("an older host: anything else in the way stops nothing, and the deploy waits as before", async () => {
  // A user's turn beside the goal: not a goal loop.
  const beside = await legacyGoalHost(["thread-G", "thread-U"]);
  beside.h.legacyTurns["thread-G"] = goalTurn(beside.h, 1_000);
  beside.h.legacyTurns["thread-U"] = { goalLoop: false, turnId: "turn-u", startedAt: beside.h.now() - 1_000 };
  await beside.h.supervisor.checkHealth();
  assert.deepEqual(beside.h.sessionStops, [], "a turn a user started keeps the drain waiting anyway");
  await beside.h.cleanup();

  // A thread the daemon's own records name as Claude cannot be a Codex goal, whatever its
  // snapshot says.
  const claude = await legacyGoalHost(["thread-G", "thread-C"]);
  claude.h.threadAdapters["thread-C"] = "claude";
  claude.h.threadAdapters["thread-G"] = "codex";
  claude.h.legacyTurns["thread-G"] = goalTurn(claude.h, 1_000);
  claude.h.legacyTurns["thread-C"] = goalTurn(claude.h, 1_000);
  await claude.h.supervisor.checkHealth();
  assert.deepEqual(claude.h.sessionStops, []);
  await claude.h.cleanup();

  // A thread whose snapshot cannot be read is never guessed at.
  const unread = await legacyGoalHost(["thread-G", "thread-X"]);
  unread.h.legacyTurns["thread-G"] = goalTurn(unread.h, 1_000);
  await unread.h.supervisor.checkHealth();
  assert.deepEqual(unread.h.sessionStops, []);
  await unread.h.cleanup();

  // Background work anywhere.
  const busy = await makeHarness([], { seedToken: "tok", tmux: true });
  busy.probeHook = () =>
    healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, active: ["thread-G"], background: ["thread-F"] });
  busy.holdHook = async () => null;
  await busy.supervisor.init();
  await new Promise<void>((resolve) => setImmediate(resolve));
  busy.legacyTurns["thread-G"] = goalTurn(busy, 1_000);
  await busy.supervisor.checkHealth();
  assert.deepEqual(busy.sessionStops, [], "a fleet elsewhere keeps the drain waiting");
  await busy.cleanup();

  // A host that answers the hold is held, never stopped.
  const modern = await makeHarness([], { seedToken: "tok", tmux: true });
  modern.probeHook = () => healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, active: ["thread-G"], background: [] });
  await modern.supervisor.init();
  await new Promise<void>((resolve) => setImmediate(resolve));
  modern.legacyTurns["thread-G"] = goalTurn(modern, 1_000);
  await modern.supervisor.checkHealth();
  assert.deepEqual(modern.sessionStops, []);
  await modern.cleanup();
});

test("an older host: a stop that fails is tried again and handed over all the same; a hand-over the new host cannot take is asked again", async () => {
  const { h, setActive } = await legacyGoalHost(["thread-G", "thread-H"]);
  const g = goalTurn(h, 1_000);
  const hTurn = goalTurn(h, 1_000);
  h.legacyTurns["thread-G"] = g;
  h.legacyTurns["thread-H"] = hTurn;
  h.sessionStopThrows = true;
  await h.supervisor.checkHealth();
  assert.deepEqual(h.sessionStops, [], "nothing stopped");
  // The same turns, still young: tried again.
  h.sessionStopThrows = false;
  await h.supervisor.checkHealth();
  assert.deepEqual(h.sessionStops, ["thread-G", "thread-H"]);
  // The replacement is up but cannot take them yet: asked again on the next tick.
  let refuse = true;
  h.resumeHook = async (ids) => {
    if (refuse) throw new Error("agent host answered 503 to the goal session resume");
    return [...ids];
  };
  setActive([]);
  await h.supervisor.checkHealth();
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  assert.equal(h.resumeCalls.length, 1, "asked once the replacement was adopted");
  refuse = false;
  await h.supervisor.checkHealth();
  assert.deepEqual(h.resumeCalls, [["thread-G", "thread-H"], ["thread-G", "thread-H"]]);
  await h.supervisor.checkHealth();
  assert.equal(h.resumeCalls.length, 2, "taken: never asked again");
  await h.cleanup();
});

test("an older host: a stop whose reply is lost may still have landed — its thread is handed over", async () => {
  const { h, setActive } = await legacyGoalHost(["thread-G"]);
  h.legacyTurns["thread-G"] = goalTurn(h, 1_000);
  // The host committed the stop, then the reply never came.
  h.sessionStopThrows = true;
  await h.supervisor.checkHealth();
  setActive([]);
  await h.supervisor.checkHealth();
  assert.equal(h.supervisor.status().hostInstanceId, "host-2");
  assert.deepEqual(h.resumeCalls, [["thread-G"]], "resumed on the replacement all the same");
  await h.cleanup();
});

test("legacyGoalTurnOf: a Codex turn with no user message behind it, started as the one before ended, is a goal loop", () => {
  // What `GET /threads/:id/thread` answers, the old host and this one alike.
  const snapshot = (overrides: {
    adapter?: string;
    turns?: Array<Record<string, unknown>>;
    activeTurnId?: string | null;
    pending?: Record<string, unknown>;
  }): unknown => ({
    kind: "snapshot",
    thread: {
      head: {
        adapter: overrides.adapter ?? "codex",
        session: { status: "running", activeTurnId: overrides.activeTurnId === undefined ? "t3" : overrides.activeTurnId }
      },
      turns: overrides.turns ?? [
        { turnId: "t1", state: "completed", userMessageId: "m1", startedAt: "2026-09-25T10:00:00.000Z", completedAt: "2026-09-25T10:00:59.000Z" },
        { turnId: "t2", state: "completed", startedAt: "2026-09-25T10:00:59.050Z", completedAt: "2026-09-25T10:01:59.000Z" },
        { turnId: "t3", state: "running", startedAt: "2026-09-25T10:01:59.040Z" }
      ],
      pending: overrides.pending ?? { approvals: [], userInputs: [] }
    }
  });
  assert.deepEqual(legacyGoalTurnOf(snapshot({})), {
    goalLoop: true,
    turnId: "t3",
    startedAt: Date.parse("2026-09-25T10:01:59.040Z")
  });
  assert.equal(legacyGoalTurnOf(snapshot({ adapter: "claude" }))?.goalLoop, false, "Codex only");
  assert.equal(
    legacyGoalTurnOf(snapshot({ activeTurnId: "t2", turns: [
      { turnId: "t1", state: "completed", userMessageId: "m1", completedAt: "2026-09-25T10:00:59.000Z" },
      { turnId: "t2", state: "running", startedAt: "2026-09-25T10:00:59.050Z" }
    ] }))?.goalLoop,
    false,
    "the first turn after a user's is not a loop yet"
  );
  assert.equal(
    legacyGoalTurnOf(snapshot({ turns: [
      { turnId: "t2", state: "completed", completedAt: "2026-09-25T10:01:59.000Z" },
      { turnId: "t3", state: "running", userMessageId: "m3", startedAt: "2026-09-25T10:01:59.040Z" }
    ] }))?.goalLoop,
    false,
    "a turn a user message opened"
  );
  assert.equal(
    legacyGoalTurnOf(snapshot({ turns: [
      { turnId: "t2", state: "completed", completedAt: "2026-09-25T10:01:59.000Z" },
      { turnId: "t3", state: "running", startedAt: "2026-09-25T10:02:09.000Z" }
    ] }))?.goalLoop,
    false,
    "started seconds after the last one ended: a /compact typed after a goal turn, not Codex continuing"
  );
  assert.equal(
    legacyGoalTurnOf(snapshot({ turns: [
      { turnId: "t2", state: "completed" },
      { turnId: "t3", state: "running", startedAt: "2026-09-25T10:01:59.040Z" }
    ] }))?.goalLoop,
    false,
    "no end to measure the gap from"
  );
  assert.equal(
    legacyGoalTurnOf(snapshot({ pending: { approvals: [{ requestId: "r1" }], userInputs: [] } }))?.goalLoop,
    false,
    "an open approval waits for the user"
  );
  assert.equal(legacyGoalTurnOf(snapshot({ activeTurnId: null })), null, "nothing running");
  assert.equal(legacyGoalTurnOf(snapshot({ activeTurnId: "gone" }))?.goalLoop, false, "a turn the window lost");
  const bare = (snapshot({}) as { thread: unknown }).thread;
  assert.equal(legacyGoalTurnOf(bare), null, "only the host's own envelope is read");
  for (const junk of [null, "x", [], { kind: "events" }, { kind: "snapshot", thread: null }, { kind: "snapshot", thread: { head: 7 } }]) {
    assert.equal(legacyGoalTurnOf(junk), null, JSON.stringify(junk));
  }
});

test("the token is regenerated AFTER the old session is killed, never before", async () => {
  // "regenerated only when no host is alive". Rewriting it while the old
  // host still answers leaves the daemon unable to authenticate to the host it
  // is waiting on.
  const h = await makeHarness([{ ok: false, reachable: false }, healthy()], {
    seedToken: "tok",
    tmux: true
  });
  await h.supervisor.init();
  assert.equal(h.tokenAtKill, "tok", "the old token works until the old process is killed");
  assert.notEqual(h.tokenAtSpawn, "tok", "the new host starts with a freshly minted token");
  assert.equal(h.tokenAtSpawn, h.supervisor.hostTokens()[0]);
  await h.cleanup();
});

test("a moved providersRevision raises agent.providers.changed", async () => {
  // the host's OWN session-start / background refresh must broadcast
  // too, not just the explicit refresh route.
  const h = await makeHarness([healthy({ providersRevision: 1 })], { seedToken: "tok", tmux: true });
  await h.supervisor.init();
  assert.equal(h.providerRevisions, 0, "the first sighting is not a change");
  h.probes = [healthy({ providersRevision: 1 })];
  await h.supervisor.checkHealth();
  assert.equal(h.providerRevisions, 0, "an unchanged revision is not an event");
  h.probes = [healthy({ providersRevision: 2 })];
  await h.supervisor.checkHealth();
  assert.equal(h.providerRevisions, 1);
  await h.cleanup();
});

test("an older host with no providersRevision never raises the event", async () => {
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: true });
  await h.supervisor.init();
  h.probes = [healthy()];
  await h.supervisor.checkHealth();
  assert.equal(h.providerRevisions, 0);
  await h.cleanup();
});

test("hostSupports reads the ADOPTED host's capabilities: an older host has none (Agent Profiles)", async () => {
  const h = await makeHarness([healthy()], { seedToken: "tok", tmux: true });
  assert.equal(h.supervisor.hostSupports("sessionProfiles"), false, "no host adopted yet");
  await h.supervisor.init();
  assert.equal(h.supervisor.isHealthy(), true);
  assert.equal(h.supervisor.hostSupports("sessionProfiles"), false, "a host that predates profiles");
  h.probes = [healthy({ capabilities: { sessionProfiles: 1 } })];
  await h.supervisor.checkHealth();
  assert.equal(h.supervisor.hostSupports("sessionProfiles"), true);
  assert.equal(h.supervisor.hostSupports("sessionProfiles", 2), false, "a later level is not implied");
  await h.cleanup();
});

test("agentHostSupports tolerates every shape an older or odd host answers", () => {
  assert.equal(agentHostSupports(null, "sessionProfiles"), false);
  assert.equal(agentHostSupports({}, "sessionProfiles"), false);
  assert.equal(agentHostSupports({ capabilities: {} }, "sessionProfiles"), false);
  assert.equal(
    agentHostSupports({ capabilities: { sessionProfiles: "1" as unknown as number } }, "sessionProfiles"),
    false
  );
  assert.equal(agentHostSupports({ capabilities: { sessionProfiles: 1 } }, "sessionProfiles"), true);
  assert.equal(agentHostSupports({ capabilities: AGENT_HOST_CAPABILITIES }, "sessionProfiles"), true);
});

test("the launch environment is built explicitly, never from process.env", (t) => {
  const previous = process.env.ORQUESTER_HTTP_PASSWORD;
  process.env.ORQUESTER_HTTP_PASSWORD = "daemon-secret-must-not-reach-host";
  t.after(() => {
    if (previous === undefined) delete process.env.ORQUESTER_HTTP_PASSWORD;
    else process.env.ORQUESTER_HTTP_PASSWORD = previous;
  });
  const env = buildAgentHostEnv({
    sessionPath: "/home/u/.local/bin:/usr/bin",
    tmpdir: "/var/lib/orquester/tmp",
    home: "/var/lib/orquester",
    npmConfigPrefix: "/var/lib/orquester/.npm-global",
    appdir: "/var/lib/orquester",
    socketPath: "/var/lib/orquester/daemon/agent-host.sock",
    daemonSocketPath: "/var/lib/orquester/daemon/daemon.sock"
  });
  assert.equal(env.PATH, "/home/u/.local/bin:/usr/bin");
  // The socket the host calls back on for session tools.
  assert.equal(env.ORQUESTER_DAEMON_SOCK, "/var/lib/orquester/daemon/daemon.sock");
  assert.equal(env.TMPDIR, "/var/lib/orquester/tmp");
  assert.equal(env.HOME, "/var/lib/orquester");
  assert.equal(env.NPM_CONFIG_PREFIX, "/var/lib/orquester/.npm-global");
  assert.equal(env.ORQUESTER_APPDIR, "/var/lib/orquester");
  // Nothing else: the daemon's own environment holds push and daemon
  // secrets, and the host must never inherit them.
  assert.equal(env.ORQUESTER_HTTP_PASSWORD, undefined);
  const optional = buildAgentHostEnv({
    sessionPath: "/usr/bin",
    appdir: "/a",
    socketPath: "/a/s.sock"
  });
  assert.equal(optional.TMPDIR, undefined);
  assert.equal(optional.HOME, undefined);
  assert.equal(optional.ORQUESTER_DAEMON_SOCK, undefined);
});

// Pending wakes (2026-10-23, thread bbd7145a): a background task that ends
// while no turn runs is handed to the agent by the provider, in a turn it
// starts by itself a second or so later. A restart in that gap lost the
// result. The host reports the gap (`pendingWakes`); the drain waits on it —
// for at most the cap — and an older host gets a grace after background work
// ends instead.

test("pending wake: the bbd7145a timeline — the end defers the drain, the wake turn runs, its settle hands over", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  const T = "bbd7145a";
  let background: string[] = [T];
  let active: string[] = [];
  let pendingWakes: Array<{ threadId: string; since: string }> = [];
  h.probeHook = () =>
    h.spawns.length === 0
      ? healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, active, background, pendingWakes })
      : healthy({ instance: "host-2" });
  await h.supervisor.init();
  assert.equal(h.spawns.length, 0, "09:19:59 — the subagent still works");

  // 09:20:10.905 — its end: the host holds it as a pending wake.
  background = [];
  pendingWakes = [{ threadId: T, since: new Date(h.now()).toISOString() }];
  h.supervisor.handleBackgroundWorkEnded(T);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 0, "the summary poll's 'background ended' no longer restarts at once");
  assert.equal(h.stopRequests, 0);
  assert.ok(h.logs.some((line) => line.includes("about to hand the agent a finished background task")), h.logs.join("\n"));
  const status = h.supervisor.restartStatus();
  assert.deepEqual(
    status.pendingRestart?.blockers.map((blocker) => [blocker.threadId, blocker.kind]),
    [[T, "wake"]],
    "Settings → Host status says what the restart waits on"
  );

  // 09:20:12 — the wake turn starts: the host clears the wake, the turn holds.
  h.advance(1_500);
  pendingWakes = [];
  active = [T];
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 0);

  // The wake turn settles: drained.
  h.advance(2_000);
  active = [];
  h.supervisor.handleTurnSettled(T);
  await h.supervisor.checkHealth();
  assert.equal(h.stopRequests, 1, "the drain goes ahead once the agent has its result");
  assert.equal(h.spawns.length, 1);
  await h.cleanup();
});

test("pending wake: one the provider never acts on holds the drain only for the cap", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true });
  const since = new Date(h.now()).toISOString();
  h.probeHook = () =>
    h.spawns.length === 0
      ? healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, background: [], pendingWakes: [{ threadId: "t1", since }] })
      : healthy({ instance: "host-2" });
  await h.supervisor.init();
  assert.equal(h.spawns.length, 0);
  h.advance(PENDING_WAKE_DRAIN_CAP_MS - 1);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 0, "still inside the cap");
  h.advance(1);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 1, "past the cap the restart goes ahead — the host's mark carries the result over");
  await h.cleanup();
});

test("pending wake: the cap is configurable", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true, pendingWakeCapMs: 5_000 });
  const since = new Date(h.now()).toISOString();
  h.probeHook = () =>
    h.spawns.length === 0
      ? healthy({ version: AGENT_HOST_PROTOCOL_VERSION + 1, background: [], pendingWakes: [{ threadId: "t1", since }] })
      : healthy({ instance: "host-2" });
  await h.supervisor.init();
  assert.equal(h.spawns.length, 0);
  h.advance(5_000);
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 1);
  await h.cleanup();
});

test("pending wake: a host from before the field gets a grace after background work ends — a settled turn of that thread ends it", async () => {
  let daemonBackground: string[] = ["t1"];
  const h = await makeHarness([], { seedToken: "tok", tmux: true, daemonBackground: () => daemonBackground });
  h.probeHook = mismatchUntilReplaced(h);
  await h.supervisor.init();
  assert.equal(h.spawns.length, 0);
  daemonBackground = [];
  h.supervisor.handleBackgroundWorkEnded("t1");
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 0, "the provider may be about to wake the agent");
  assert.deepEqual(
    h.supervisor.restartStatus().pendingRestart?.blockers.map((blocker) => blocker.kind),
    ["wake"]
  );
  // The wake came and went: its settle hands over at once.
  h.supervisor.handleTurnSettled("t1");
  await h.supervisor.checkHealth();
  assert.equal(h.spawns.length, 1);
  await h.cleanup();
});

test("restart status: every blocker per thread — a turn, a shell with its command and age, a subagent", async () => {
  const h = await makeHarness([], { seedToken: "tok", tmux: true, codeStamp: "f5aff27f7805aaaa" });
  h.probeHook = () =>
    healthy({
      codeStamp: "1570de7c8ee6bbbb",
      active: ["t-turn"],
      background: ["t-bg"],
      pendingWakes: [],
      backgroundTasks: [
        { threadId: "t-bg", taskId: "b1", kind: "background", since: "2026-10-23T09:00:00.000Z", title: "Run the suite", command: "pnpm test > /tmp/x.log", stoppable: true },
        { threadId: "t-bg", taskId: "a1", kind: "agent", since: "2026-10-23T09:01:00.000Z", stoppable: false }
      ]
    });
  await h.supervisor.init();
  assert.equal(h.spawns.length, 0);
  const status = h.supervisor.restartStatus();
  assert.equal(status.codeStamp, "1570de7c8ee6bbbb");
  assert.equal(status.checkoutCodeStamp, "f5aff27f7805aaaa");
  assert.deepEqual(status.pendingRestart?.blockers, [
    { threadId: "t-turn", kind: "turn" },
    { threadId: "t-bg", kind: "background", taskId: "b1", since: "2026-10-23T09:00:00.000Z", stoppable: true, title: "Run the suite", command: "pnpm test > /tmp/x.log" },
    { threadId: "t-bg", kind: "agent", taskId: "a1", since: "2026-10-23T09:01:00.000Z", stoppable: false }
  ]);
  await h.cleanup();
});

// a pending update waits for the drain for at most the grace, on a
// host whose `/stop` resumes what it cuts — and never forces one that cannot.

/** A stale host (moved code stamp) with a running turn until the replacement is spawned. */
function staleBusyUntilReplaced(h: Harness, capabilities: AgentHostHealthResponse["capabilities"]): () => ProbeOutcome {
  return () =>
    h.spawns.length === 0
      ? healthy({ codeStamp: "a".repeat(40), active: ["t-busy"], background: [], pendingWakes: [], capabilities })
      : healthy({ instance: "host-2", codeStamp: "b".repeat(40), background: [], pendingWakes: [] });
}

/** Resolves once the supervisor has adopted `instance`. */
function adopted(h: Harness, instance: string): Promise<void> {
  return new Promise((resolve) => {
    const off = h.supervisor.onChange((status) => {
      if (status.state === "healthy" && status.hostInstanceId === instance) {
        off();
        resolve();
      }
    });
  });
}

test("update grace: a busy stale host that resumes chats is restarted when the grace runs out, without a health tick", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const h = await makeHarness([], { seedToken: "tok", tmux: true, codeStamp: "b".repeat(40) });
  h.probeHook = staleBusyUntilReplaced(h, { continuationRevival: 1 });
  h.hostExitsAfterPolls = 0;
  const passTime = (ms: number) => {
    h.advance(ms);
    t.mock.timers.tick(ms);
  };
  await h.supervisor.init();
  assert.equal(h.spawns.length, 0, "a busy host is not restarted at once");
  const status = h.supervisor.restartStatus();
  assert.equal(status.pendingRestart?.restartsAt, new Date(h.now() + AGENT_HOST_UPDATE_GRACE_MS).toISOString());
  assert.equal(status.restartResumesChats, true);

  passTime(AGENT_HOST_UPDATE_GRACE_MS - 1);
  assert.equal(h.stopRequests, 0, "not before the grace is over");
  const replaced = adopted(h, "host-2");
  passTime(1);
  await replaced;
  assert.equal(h.stopRequests, 1, "restarted through /stop, which marks the working chats for continuation");
  assert.equal(h.spawns.length, 1);
  assert.equal(h.supervisor.restartStatus().pendingRestart, null);
  await h.cleanup();
});

test("update grace: a host without continuationRevival is never forced — it waits for the drain without limit", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const h = await makeHarness([], { seedToken: "tok", tmux: true, codeStamp: "b".repeat(40) });
  h.probeHook = staleBusyUntilReplaced(h, { continuationRevival: 0 });
  await h.supervisor.init();
  for (let i = 0; i < 8; i += 1) {
    h.advance(AGENT_HOST_UPDATE_GRACE_MS);
    t.mock.timers.tick(AGENT_HOST_UPDATE_GRACE_MS);
    await h.supervisor.checkHealth();
  }
  assert.equal(h.stopRequests, 0, "its /stop would leave the chats it cuts stopped");
  assert.equal(h.spawns.length, 0);
  const status = h.supervisor.restartStatus();
  assert.equal(status.pendingRestart?.restartsAt, null);
  assert.equal(status.restartResumesChats, false);
  await h.cleanup();
});
