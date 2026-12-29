import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, it } from "node:test";

import type {
  AgentAdapterId,
  ProviderSnapshot,
  RuntimeEvent
} from "@orquester/api/agent-chat";

import {
  createProviderSnapshotRegistry
} from "./provider-snapshots.ts";
import { createRecordingLogger, createTestClock } from "./testing/fakes.ts";
import { DeadlineExceededError } from "../support/deadline.ts";

function snapshotFor(id: AgentAdapterId, overrides: Partial<ProviderSnapshot> = {}): ProviderSnapshot {
  return {
    id,
    refIds: [id],
    installed: true,
    version: "1.0.0",
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "1970-01-01T00:00:00.000Z",
    models: [],
    slashCommands: [],
    skills: [],
    capabilities: {
      sessionModelSwitch: "in-session",
      showPlanModeToggle: true,
      reportsContextWindow: true,
      compaction: { type: "native" }
    },
    ...overrides
  };
}

/** The v2 cache file's shape, as the tests read and write it. */
interface CacheFile {
  version: number;
  providers: Record<
    string,
    {
      identity: {
        adapterId: string;
        hostProtocolVersion: number;
        binPath?: string | null;
        version?: string | null;
        binRealPath?: string | null;
        binMtimeMs?: number | null;
        binSizeBytes?: number | null;
      };
      snapshot: ProviderSnapshot;
    }
  >;
}

function identityFor(
  id: AgentAdapterId,
  overrides: Partial<CacheFile["providers"][string]["identity"]> = {}
): CacheFile["providers"][string]["identity"] {
  return { adapterId: id, hostProtocolVersion: 1, binPath: `/usr/bin/${id}`, ...overrides };
}

async function writeCache(
  stateDir: string,
  providers: CacheFile["providers"],
  version = 2
): Promise<void> {
  await writeFile(
    join(stateDir, "provider-snapshots.json"),
    JSON.stringify({ version, providers })
  );
}

async function withRegistry<T>(
  run: (input: {
    registry: ReturnType<typeof createProviderSnapshotRegistry>;
    probe: { calls: number; next: ProviderSnapshot; lastCwd?: string; gate?: Promise<void> };
    stateDir: string;
  }) => Promise<T>
): Promise<T> {
  const stateDir = await mkdtemp(join(tmpdir(), "provider-snapshots-"));
  const probe = { calls: 0, next: snapshotFor("claude") } as {
    calls: number;
    next: ProviderSnapshot;
    lastCwd?: string;
    gate?: Promise<void>;
  };
  const registry = createProviderSnapshotRegistry({
    probes: [
      {
        id: "claude",
        refresh: async (input?: { cwd?: string }) => {
          probe.calls += 1;
          probe.lastCwd = input?.cwd;
          if (probe.gate) await probe.gate;
          return probe.next;
        }
      }
    ],
    stateDir,
    logger: createRecordingLogger(),
    clock: createTestClock(0)
  });
  try {
    return await run({ registry, probe, stateDir });
  } finally {
    registry.stop();
    await registry.flush();
    await rm(stateDir, { recursive: true, force: true, maxRetries: 3 });
  }
}

const pendingClaude = (checkedAt: string): ProviderSnapshot =>
  snapshotFor("claude", {
    installed: false,
    version: null,
    status: "unknown",
    message: "Claude provider status has not been checked in this session yet.",
    auth: { status: "unknown" },
    checkedAt,
    models: [{ slug: "opus", name: "Opus", isDefault: true, capabilities: null }]
  });

interface Harness {
  registry: ReturnType<typeof createProviderSnapshotRegistry>;
  probe: {
    calls: number;
    next: ProviderSnapshot;
    gate?: { promise: Promise<void>; open(): void } | undefined;
  };
  stateDir: string;
}

async function withSeeded<T>(
  run: (input: Harness) => Promise<T>,
  options: {
    binPath?: string;
    stateDir?: string;
    pending?: (checkedAt: string) => ProviderSnapshot;
  } = {}
): Promise<T> {
  const stateDir = options.stateDir ?? (await mkdtemp(join(tmpdir(), "provider-pending-")));
  const probe: Harness["probe"] = { calls: 0, next: snapshotFor("claude") };
  const registry = createProviderSnapshotRegistry({
    probes: [
      {
        id: "claude",
        pending: options.pending ?? pendingClaude,
        identity: () => ({ binPath: options.binPath ?? "/usr/bin/claude" }),
        refresh: async () => {
          probe.calls += 1;
          if (probe.gate) await probe.gate.promise;
          return probe.next;
        }
      }
    ],
    stateDir,
    logger: createRecordingLogger(),
    clock: createTestClock(0)
  });
  try {
    return await run({ registry, probe, stateDir });
  } finally {
    registry.stop();
    await registry.flush();
    if (options.stateDir === undefined) {
      await rm(stateDir, { recursive: true, force: true, maxRetries: 3 });
    }
  }
}

describe("provider snapshot registry", () => {
  it("the registry honours a probe's own ceiling", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const stateDir = await mkdtemp(join(tmpdir(), "provider-probe-ceiling-"));
    let started!: () => void;
    const probing = new Promise<void>((resolve) => { started = resolve; });
    const registry = createProviderSnapshotRegistry({
      probes: [{
        id: "opencode",
        timeoutMs: 45_000,
        refresh: () => {
          started();
          return new Promise<ProviderSnapshot>(() => {});
        }
      }],
      stateDir,
      logger: createRecordingLogger()
    });
    t.after(async () => {
      registry.stop();
      await registry.flush();
      await rm(stateDir, { recursive: true, force: true });
    });
    let settled = false;
    const refreshing = registry.refresh("opencode");
    refreshing.then(() => { settled = true; }, () => { settled = true; });
    const rejected = assert.rejects(refreshing, DeadlineExceededError);
    await probing;
    t.mock.timers.tick(44_999);
    await new Promise<void>((resolve) => setImmediate(resolve));
    assert.equal(settled, false, "a cold probe retains its declared budget");
    t.mock.timers.tick(1);
    await rejected;
  });

  it("caches, notifies on change and short-circuits an identical configuration", async () => {
    await withRegistry(async ({ registry, probe }) => {
      const changed: AgentAdapterId[] = [];
      registry.onChange((id) => changed.push(id));

      await registry.refresh("claude");
      assert.deepEqual(changed, ["claude"]);
      assert.equal(registry.get("claude")?.version, "1.0.0");

      // Same content, later stamp: no change event.
      probe.next = snapshotFor("claude", { checkedAt: "1970-01-02T00:00:00.000Z" });
      await registry.refresh("claude");
      assert.deepEqual(changed, ["claude"]);

      probe.next = snapshotFor("claude", { version: "1.1.0" });
      await registry.refresh("claude");
      assert.deepEqual(changed, ["claude", "claude"]);
    });
  });

  it("a probe that finishes after stop() persists nothing and never recreates the state directory", async () => {
    // The host stops with a probe still in flight — the boot refresh, a
    // per-cwd one — and its appdir may be gone the moment its stop resolves (a
    // test's temp root): the late probe's write `mkdir -p`'d it back.
    await withRegistry(async ({ registry, probe, stateDir }) => {
      let release: () => void = () => undefined;
      probe.gate = new Promise<void>((resolve) => {
        release = () => resolve();
      });
      probe.next = snapshotFor("claude", { version: "2.0.0" });
      const late = registry.refresh("claude");
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 1, "the probe is in flight");

      registry.stop();
      await rm(stateDir, { recursive: true, force: true });
      release();
      await late;
      await registry.flush();

      assert.equal(existsSync(stateDir), false, "a stopped registry writes nothing, and makes no directory");
    });
  });

  it("serialises refreshes so two clients opening Settings run one probe at a time", async () => {
    await withRegistry(async ({ registry, probe }) => {
      let release: () => void = () => undefined;
      probe.gate = new Promise<void>((resolve) => {
        release = () => resolve();
      });
      const first = registry.refresh("claude");
      const second = registry.refresh("claude");
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 1, "the second refresh waits on the permit");
      release();
      probe.gate = undefined;
      await Promise.all([first, second]);
      assert.equal(probe.calls, 2);
    });
  });

  it("only runs the background loop while something is watching", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    await withRegistry(async ({ registry, probe }) => {
      t.mock.timers.tick(5 * 60_000);
      assert.equal(probe.calls, 0, "no watcher, no probe");

      const release = registry.addWatcher();
      await new Promise((resolve) => setImmediate(resolve));
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 1, "the first watcher primes the empty registry at once");
      t.mock.timers.tick(5 * 60_000);
      await new Promise((resolve) => setImmediate(resolve));
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 2, "then the interval keeps it fresh");

      release();
      t.mock.timers.tick(15 * 60_000);
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 2, "the loop stops once nothing is watching");
    });
  });

  it("a watcher on a registry warmed from the cache does not re-probe at once", async () => {
    await withRegistry(async ({ registry, probe, stateDir }) => {
      await registry.refresh("claude");
      await registry.flush();
      assert.equal(probe.calls, 1);
      const reloaded = createProviderSnapshotRegistry({
        probes: [{ id: "claude", refresh: async () => { probe.calls += 1; return probe.next; } }],
        stateDir,
        logger: createRecordingLogger(),
        clock: createTestClock(0)
      });
      try {
        await reloaded.load();
        assert.equal(reloaded.all().length, 1, "served from the cache");
        const release = reloaded.addWatcher();
        await new Promise((resolve) => setImmediate(resolve));
        await new Promise((resolve) => setImmediate(resolve));
        assert.equal(probe.calls, 1, "the cache satisfies the first read; the interval refreshes it");
        release();
      } finally {
        reloaded.stop();
        await reloaded.flush();
      }
    });
  });

  it("never re-probes a cwd it already holds and collapses concurrent ones", async () => {
    await withRegistry(async ({ registry, probe }) => {
      probe.next = snapshotFor("claude", {
        workspaceSnapshots: [
          { cwd: "/work/p", checkedAt: "1970-01-01T00:00:00.000Z", slashCommands: [], skills: [] }
        ]
      });
      registry.ensureWorkspaceSnapshot("claude", "/work/p");
      registry.ensureWorkspaceSnapshot("claude", "/work/p");
      await new Promise((resolve) => setImmediate(resolve));
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 1);
      registry.ensureWorkspaceSnapshot("claude", "/work/p");
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 1, "a cwd already present is never re-probed");
      assert.equal(probe.lastCwd, "/work/p");
    });
  });

  it("keeps each array independently, including on a machine-level probe", async () => {
    await withRegistry(async ({ registry, probe }) => {
      const skills = [{ name: "review", path: "/s", enabled: true }];
      probe.next = snapshotFor("claude", { slashCommands: [{ name: "compact" }], skills });
      await registry.refresh("claude");

      // A transient skills-dir failure must not erase it or pin a healthy command list.
      probe.next = snapshotFor("claude", { slashCommands: [{ name: "compact" }, { name: "review" }], skills: [] });
      await registry.refresh("claude");
      assert.deepEqual(registry.get("claude")?.skills, [{ name: "review", path: "/s", enabled: true }]);
      assert.deepEqual(registry.get("claude")?.slashCommands, [{ name: "compact" }, { name: "review" }]);
    });
  });

  it("merges a sparse rate-limit update onto the cached snapshot by window id", async () => {
    await withRegistry(async ({ registry }) => {
      await registry.refresh("claude");
      const event = {
        eventId: "e1",
        threadId: "t1",
        createdAt: "1970-01-01T00:00:00.000Z",
        type: "account.rate-limits.updated",
        payload: {
          limits: {
            windows: [
              { id: "weekly", kind: "weekly", label: "Weekly", usedPercent: 42 }
            ]
          }
        }
      } as unknown as RuntimeEvent;
      registry.applyUsageLimits("claude", event);
      assert.equal(registry.get("claude")?.usageLimits?.windows[0]?.usedPercent, 42);

      registry.applyUsageLimits("claude", {
        ...event,
        payload: {
          limits: { windows: [{ id: "weekly", kind: "weekly", label: "Weekly", usedPercent: 91 }] }
        }
      } as unknown as RuntimeEvent);
      assert.equal(registry.get("claude")?.usageLimits?.windows.length, 1);
      assert.equal(registry.get("claude")?.usageLimits?.windows[0]?.usedPercent, 91);
    });
  });

  it("persists the cache keyed by the agent id it was written for, and ignores a mismatch", async () => {
    await withRegistry(async ({ registry, stateDir }) => {
      await registry.refresh("claude");
      // The persist is fire-and-forget; give it a turn of the loop.
      await registry.flush();
      const raw = JSON.parse(
        await readFile(join(stateDir, "provider-snapshots.json"), "utf8")
      ) as CacheFile;
      assert.equal(raw.version, 2);
      assert.equal(raw.providers.claude?.snapshot.id, "claude");
      // Identity lives INSIDE the file, next to the payload it stamps.
      assert.equal(raw.providers.claude?.identity.adapterId, "claude");
      assert.equal(raw.providers.claude?.identity.hostProtocolVersion, 1);

      const reload = () => createProviderSnapshotRegistry({
        probes: [{ id: "claude", refresh: async () => snapshotFor("claude") }],
        stateDir,
        logger: createRecordingLogger(),
        clock: createTestClock(0)
      });
      const valid = reload();
      await valid.load();
      assert.equal(valid.get("claude")?.version, "1.0.0");
      valid.stop();

      // Only the payload identity changes; the provider remains configured.
      await writeCache(stateDir, {
        claude: { ...raw.providers.claude!, snapshot: snapshotFor("codex") }
      });
      const mismatched = reload();
      await mismatched.load();
      assert.equal(mismatched.get("claude"), null);
      mismatched.stop();
    });
  });

  it("ignores an unreadable cache rather than failing startup", async () => {
    await withRegistry(async ({ registry, stateDir }) => {
      await writeFile(join(stateDir, "provider-snapshots.json"), "{not json");
      await registry.load();
      assert.equal(registry.get("claude"), null);
      await registry.refresh("claude");
      assert.equal(registry.get("claude")?.version, "1.0.0");
    });
  });
});

describe("an auth.status error is written in the shape the toast reads", () => {
  const authStatus = (payload: object): RuntimeEvent =>
    ({
      eventId: "auth-1",
      threadId: "thread-1",
      createdAt: "1970-01-01T00:00:01.000Z",
      type: "auth.status",
      payload
    }) as unknown as RuntimeEvent;

  it("stores `error`, not `degraded`, so the client actually raises it", async () => {
    await withRegistry(async ({ registry }) => {
      await registry.refresh("claude");
      registry.applyAuthStatus("claude", authStatus({ error: "Session expired, run /login" }));

      const after = registry.get("claude")!;
      // The probes set `degraded` for reasons that have nothing to do with auth,
      // so the client deliberately ignores it.
      assert.equal(after.status, "error");
      assert.equal(after.auth.status, "unknown");
      assert.equal(after.message, "Session expired, run /login");
    });
  });

  for (const status of ["degraded", "error"] as const) {
    it(`a clean auth.status leaves a probe's \`${status}\` verdict alone`, async () => {
      await withRegistry(async ({ registry, probe }) => {
        probe.next = snapshotFor("claude", { status, message: "Not signed in.", auth: { status: "unauthenticated" } });
        await registry.refresh("claude");
        registry.applyAuthStatus("claude", authStatus({}));
        assert.deepEqual(registry.get("claude"), probe.next);

        registry.applyAuthStatus("claude", authStatus({ error: "Session expired" }));
        registry.applyAuthStatus("claude", authStatus({ error: "Session expired again" }));
        assert.equal(registry.get("claude")?.message, "Session expired again");
        registry.applyAuthStatus("claude", authStatus({}));
        assert.deepEqual(registry.get("claude"), probe.next, "a turn's error gives way to the verdict it replaced");
      });
    });
  }

  it("clears back to ready on a clean auth.status, once the sign-in is over", async () => {
    await withRegistry(async ({ registry, probe }) => {
      await registry.refresh("claude");
      registry.applyAuthStatus("claude", authStatus({ error: "Session expired" }));
      registry.applyAuthStatus("claude", authStatus({ isAuthenticating: true }));
      assert.equal(registry.get("claude")?.status, "error");

      registry.applyAuthStatus("claude", authStatus({ isAuthenticating: false }));
      assert.deepEqual(registry.get("claude"), probe.next);
    });
  });

  it("a full probe's own error outlives the turn's error before it", async () => {
    await withRegistry(async ({ registry, probe }) => {
      await registry.refresh("claude");
      registry.applyAuthStatus("claude", authStatus({ error: "Session expired" }));
      probe.next = snapshotFor("claude", { status: "error", message: "Not signed in.", auth: { status: "unauthenticated" } });
      await registry.refresh("claude");
      registry.applyAuthStatus("claude", authStatus({}));
      assert.deepEqual(registry.get("claude"), probe.next);
    });
  });

  it("a turn's auth error is not cached: a restarted host serves the probe's verdict", async () => {
    await withRegistry(async ({ registry, probe, stateDir }) => {
      await registry.refresh("claude");
      registry.applyAuthStatus("claude", authStatus({ error: "Session expired" }));
      await registry.flush();
      const cache = JSON.parse(await readFile(join(stateDir, "provider-snapshots.json"), "utf8")) as CacheFile;
      assert.deepEqual(cache.providers.claude?.snapshot, probe.next);
    });
  });
});

// ---------------------------------------------------------------------------
// a fresh host never answers `GET /providers` with `[]`
// ---------------------------------------------------------------------------

/**
 * The three layers, each pinned where it can fail on its own.
 *
 * *T3: `makeManagedServerProvider.ts:69-73` (the pending seed), `:280-284`
 * (the forced boot probe), `Layers/ProviderRegistry.ts:292-352` + `:743-751`
 * (the correlated cache hydrated over the seed).*
 */
describe("boot: pending seed, correlated cache, forced boot probe", () => {
  it("layer 1: seeds a pending snapshot at construction, before load() and before any probe", async () => {
    await withSeeded(async ({ registry, probe }) => {
      // Nothing was awaited between construction and this line.
      const seeded = registry.get("claude");
      assert.ok(seeded, "GET /providers must never answer []");
      assert.equal(probe.calls, 0, "the seed costs no probe");
      assert.equal(seeded.status, "unknown");
      assert.equal(seeded.auth.status, "unknown");
      assert.equal(seeded.installed, false);

      // The whole point: a pending row is still LAUNCHABLE.
      assert.equal(seeded.models.length, 1);
      assert.deepEqual(
        registry.all().map((row) => row.id),
        ["claude"]
      );
    });
  });

  it("a cache write for a probed provider excludes another provider's pending seed", async (t) => {
    const stateDir = await mkdtemp(join(tmpdir(), "provider-pending-"));
    const registry = createProviderSnapshotRegistry({
      probes: [
        { id: "claude", pending: pendingClaude, refresh: async () => snapshotFor("claude") },
        { id: "codex", refresh: async () => snapshotFor("codex") }
      ],
      stateDir,
      logger: createRecordingLogger(),
      clock: createTestClock(0)
    });
    t.after(async () => {
      registry.stop();
      await registry.flush();
      await rm(stateDir, { recursive: true, force: true });
    });

    await registry.refresh("codex");
    await registry.flush();

    assert.equal(registry.get("claude")?.status, "unknown");
    const cached = JSON.parse(await readFile(join(stateDir, "provider-snapshots.json"), "utf8")) as CacheFile;
    assert.deepEqual(Object.keys(cached.providers), ["codex"]);
  });

  it("layer 2: an uncorrelated cached snapshot is discarded and the pending seed stands", async () => {
    const stateDir = await mkdtemp(join(tmpdir(), "provider-pending-"));
    try {
      // The binary moved under us — an `npm install -g` into a different prefix.
      await writeCache(stateDir, {
        claude: {
          identity: identityFor("claude", { binPath: "/old/prefix/bin/claude" }),
          snapshot: snapshotFor("claude", { version: "1.0.0" })
        }
      });
      await withSeeded(
        async ({ registry }) => {
          await registry.load();
          const after = registry.get("claude")!;
          assert.equal(after.status, "unknown", "the stale payload never reaches a client");
          assert.equal(after.version, null);
        },
        { stateDir, binPath: "/new/prefix/bin/claude" }
      );
    } finally {
      await rm(stateDir, { recursive: true, force: true, maxRetries: 3 });
    }
  });

  it("layer 2: a v1 identity-less payload is discarded", async () => {
    const stateDir = await mkdtemp(join(tmpdir(), "provider-pending-"));
    try {
      await writeFile(
        join(stateDir, "provider-snapshots.json"),
        JSON.stringify({ version: 1, providers: { claude: snapshotFor("claude") } })
      );
      await withSeeded(
        async ({ registry }) => {
          await registry.load();
          assert.equal(registry.get("claude")?.status, "unknown");
        },
        { stateDir }
      );
    } finally {
      await rm(stateDir, { recursive: true, force: true, maxRetries: 3 });
    }
  });

  it("layer 2: a payload from another protocol version is discarded", async () => {
    const stateDir = await mkdtemp(join(tmpdir(), "provider-pending-"));
    try {
      await writeCache(stateDir, {
        claude: {
          identity: identityFor("claude", { hostProtocolVersion: 99 }),
          snapshot: snapshotFor("claude")
        }
      });
      await withSeeded(
        async ({ registry }) => {
          await registry.load();
          assert.equal(registry.get("claude")?.status, "unknown");
        },
        { stateDir }
      );
    } finally {
      await rm(stateDir, { recursive: true, force: true, maxRetries: 3 });
    }
  });

  it("layer 3: startBootRefresh probes every provider, returns synchronously, and is idempotent", async () => {
    await withSeeded(async ({ registry, probe }) => {
      let gateOpen = (): void => undefined;
      probe.gate = {
        promise: new Promise<void>((resolve) => {
          gateOpen = resolve;
        }),
        open: () => gateOpen()
      };

      registry.startBootRefresh();
      // Fire-and-forget: it returned without awaiting the (still-blocked) probe.
      assert.equal(registry.get("claude")?.status, "unknown", "the seed serves meanwhile");

      // A second call while the first pass runs does nothing.
      registry.startBootRefresh();

      probe.next = snapshotFor("claude", { version: "2.1.210" });
      probe.gate.open();
      probe.gate = undefined;
      await registry.refresh("claude");
      await registry.flush();

      assert.equal(registry.get("claude")?.status, "ready");
      assert.equal(registry.get("claude")?.version, "2.1.210");
      assert.equal(probe.calls, 2, "one boot pass plus the explicit one above");
    });
  });

  it("layer 3: a correlated cache makes boot refresh a no-op", async () => {
    const stateDir = await mkdtemp(join(tmpdir(), "provider-pending-"));
    try {
      await writeCache(stateDir, {
        claude: {
          identity: identityFor("claude", { binPath: "/usr/bin/claude" }),
          snapshot: snapshotFor("claude", { version: "2.1.210" })
        }
      });
      await withSeeded(
        async ({ registry, probe }) => {
          await registry.load();
          registry.startBootRefresh();
          await new Promise<void>((resolve) => setImmediate(resolve));

          assert.equal(probe.calls, 0, "boot must serve the correlated cache without a live probe");
          await registry.refresh("claude");
          assert.equal(probe.calls, 1, "an explicit refresh still probes the provider");
        },
        { stateDir, binPath: "/usr/bin/claude" }
      );
    } finally {
      await rm(stateDir, { recursive: true, force: true, maxRetries: 3 });
    }
  });

  it("a cached 'not installed' row stamped with a resolved binary is re-probed at boot", async () => {
    const stateDir = await mkdtemp(join(tmpdir(), "provider-pending-"));
    try {
      // Written by a host whose adapter held a stale null bin: the probe said
      // "not found" while the registry's PATH walk had already found the CLI.
      await writeCache(stateDir, {
        claude: {
          identity: identityFor("claude", { binPath: "/usr/bin/claude" }),
          snapshot: snapshotFor("claude", { installed: false, status: "error", models: [] })
        }
      });
      await withSeeded(
        async ({ registry, probe }) => {
          await registry.load();
          assert.notEqual(registry.get("claude")?.status, "error", "the contradictory row is not served");
          registry.startBootRefresh();
          // Queued behind the boot pass on the one-permit chain, so once this
          // settles the boot pass has run too.
          await registry.refreshDetailed("claude");
          assert.equal(probe.calls, 2, "boot probed the installed CLI, then the explicit refresh did");
        },
        { stateDir, binPath: "/usr/bin/claude" }
      );
    } finally {
      await rm(stateDir, { recursive: true, force: true, maxRetries: 3 });
    }
  });

  it("a per-cwd probe over the pending seed leaves the provider to the boot refresh", async () => {
    await withSeeded(async ({ registry, probe }) => {
      registry.ensureWorkspaceSnapshot("claude", "/work/p");
      await new Promise((resolve) => setImmediate(resolve));
      await new Promise((resolve) => setImmediate(resolve));
      registry.startBootRefresh();
      await new Promise((resolve) => setImmediate(resolve));
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 2, "the cwd probe, then the boot pass");
      assert.equal(registry.get("claude")?.status, "ready");
      assert.equal(registry.get("claude")?.workspaceSnapshots?.[0]?.cwd, "/work/p", "the overlay stays");
    });
  });

  it("the first watcher's priming is a no-op once the boot probe has run", async () => {
    await withSeeded(async ({ registry, probe }) => {
      registry.startBootRefresh();
      await registry.refresh("claude");
      const after = probe.calls;
      const release = registry.addWatcher();
      await registry.refresh("claude");
      // The watcher itself added no extra pass; only the explicit one above.
      assert.equal(probe.calls, after + 1);
      release();
    });
  });
});

// ---------------------------------------------------------------------------
// a MOVED binary re-probes itself on the next read
// ---------------------------------------------------------------------------

/**
 * The installer's bin is a symlink: an update moves its target, never `binPath`,
 * so the identity must carry the stat.
 */
describe("a moved CLI binary re-probes itself on the next read", () => {
  interface BinHarness {
    registry: ReturnType<typeof createProviderSnapshotRegistry>;
    probe: { calls: number; next: ProviderSnapshot };
    clock: ReturnType<typeof createTestClock>;
    stateDir: string;
    /** The stable path the probe resolves — a symlink, as on the real host. */
    binPath: string;
    /** Point the symlink at another installed version; answers the target. */
    installVersion(version: string): Promise<string>;
  }

  async function withMovableBin<T>(run: (input: BinHarness) => Promise<T>): Promise<T> {
    const stateDir = await mkdtemp(join(tmpdir(), "provider-moved-bin-"));
    const binPath = join(stateDir, "bin", "claude");
    await mkdir(join(stateDir, "bin"), { recursive: true });
    const installVersion = async (version: string): Promise<string> => {
      const dir = join(stateDir, "versions", version);
      await mkdir(dir, { recursive: true });
      const target = join(dir, "claude");
      // The size differs per version, so a filesystem with a coarse mtime still
      // sees a different binary.
      await writeFile(target, `#!/bin/sh\necho ${version}${"x".repeat(version.length)}\n`);
      await rm(binPath, { force: true });
      await symlink(target, binPath);
      return target;
    };
    await installVersion("2.1.278");
    const probe = { calls: 0, next: snapshotFor("claude", { version: "2.1.278" }) };
    const clock = createTestClock(0);
    const registry = createProviderSnapshotRegistry({
      probes: [
        {
          id: "claude",
          pending: pendingClaude,
          identity: () => ({ binPath }),
          refresh: async () => {
            probe.calls += 1;
            return probe.next;
          }
        }
      ],
      stateDir,
      logger: createRecordingLogger(),
      clock
    });
    try {
      return await run({ registry, probe, clock, stateDir, binPath, installVersion });
    } finally {
      registry.stop();
      await registry.flush();
      await rm(stateDir, { recursive: true, force: true, maxRetries: 3 });
    }
  }

  /** Resolves on the next snapshot change — never on elapsed time. */
  function nextChange(registry: ReturnType<typeof createProviderSnapshotRegistry>): Promise<void> {
    return new Promise<void>((resolve) => {
      const off = registry.onChange(() => {
        off();
        resolve();
      });
    });
  }

  it("a read schedules exactly ONE background refresh, and the rate limit holds the next off", async () => {
    await withMovableBin(async ({ registry, probe, clock, installVersion }) => {
      await registry.refresh("claude");
      assert.equal(probe.calls, 1);

      // A read with the binary untouched must cost nothing.
      registry.all();
      registry.all();
      assert.equal(probe.calls, 1, "an unchanged binary never schedules a refresh");

      // The update: the symlink now points at a different install.
      await installVersion("2.1.280");
      probe.next = snapshotFor("claude", { version: "2.1.280" });

      // Still inside the rate-limit window opened by the reads above: a busy
      // client polling `/providers` cannot turn every poll into a stat.
      registry.all();
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 1, "a read within the window is not even stat'ed");

      clock.advance(5_000);
      const changed = nextChange(registry);
      const served = registry.all();
      assert.equal(
        served[0]?.version,
        "2.1.278",
        "the current snapshot is served meanwhile; a read never awaits the refresh"
      );
      // Idempotent: a busy client polling `/providers` gets one refresh, not one
      // per request.
      registry.all();
      registry.all();
      await changed;
      assert.equal(probe.calls, 2, "exactly one background refresh");
      assert.equal(registry.get("claude")?.version, "2.1.280");

      // A THIRD install inside the rate-limit window is not even stat'ed.
      await installVersion("2.1.281");
      probe.next = snapshotFor("claude", { version: "2.1.281" });
      registry.all();
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 2, "a second read within the window schedules none");

      // Past the window it is picked up.
      clock.advance(5_000);
      const again = nextChange(registry);
      registry.all();
      await again;
      assert.equal(probe.calls, 3);
      assert.equal(registry.get("claude")?.version, "2.1.281");
    });
  });

  it("the refreshed snapshot is cached under the NEW bin identity", async () => {
    await withMovableBin(async ({ registry, probe, stateDir, binPath, installVersion }) => {
      await registry.refresh("claude");
      await registry.flush();
      const before = JSON.parse(
        await readFile(join(stateDir, "provider-snapshots.json"), "utf8")
      ) as CacheFile;
      assert.equal(before.providers.claude?.identity.binPath, binPath);
      const firstReal = before.providers.claude?.identity.binRealPath;
      assert.ok(firstReal, "the stat identity is written beside the snapshot");

      const target = await installVersion("2.1.280");
      probe.next = snapshotFor("claude", { version: "2.1.280" });
      const changed = nextChange(registry);
      registry.all();
      await changed;
      await registry.flush();

      const after = JSON.parse(
        await readFile(join(stateDir, "provider-snapshots.json"), "utf8")
      ) as CacheFile;
      assert.equal(after.providers.claude?.identity.binPath, binPath, "the symlink never moved");
      assert.equal(after.providers.claude?.identity.binRealPath, target, "what it points at did");
      assert.notEqual(after.providers.claude?.identity.binRealPath, firstReal);
      assert.equal(after.providers.claude?.snapshot.version, "2.1.280");
    });
  });

  it("a per-cwd probe keeps the held catalogue's own bin identity, so the next read re-probes", async () => {
    await withMovableBin(async ({ registry, probe, installVersion }) => {
      await registry.refresh("claude");
      await installVersion("2.1.280");
      probe.next = snapshotFor("claude", { version: "2.1.280" });
      registry.ensureWorkspaceSnapshot("claude", "/work/p");
      await new Promise((resolve) => setImmediate(resolve));
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 2, "the cwd probe ran under the new binary");

      assert.equal(registry.all()[0]?.version, "2.1.278", "the machine catalogue is still the old one");
      await new Promise((resolve) => setImmediate(resolve));
      await new Promise((resolve) => setImmediate(resolve));
      assert.equal(probe.calls, 3);
      assert.equal(registry.get("claude")?.version, "2.1.280");
    });
  });

  it("the disk cache refuses to hydrate a row whose bin identity moved", async () => {
    await withMovableBin(async ({ registry, stateDir, binPath, installVersion }) => {
      // A cache written while the symlink still pointed at the old install …
      await writeCache(stateDir, {
        claude: {
          identity: {
            adapterId: "claude",
            hostProtocolVersion: 1,
            binPath,
            binRealPath: join(stateDir, "versions", "2.1.278", "claude"),
            binMtimeMs: 1,
            binSizeBytes: 1
          },
          snapshot: snapshotFor("claude", { version: "2.1.278" })
        }
      });
      // … and an update that moved it since.
      await installVersion("2.1.280");

      await registry.load();
      const after = registry.get("claude")!;
      assert.equal(after.status, "unknown", "the stale payload never reaches a client");
      assert.equal(after.version, null);
    });
  });
});

// ---------------------------------------------------------------------------
// every served row carries the adapter's CURRENT capabilities
// ---------------------------------------------------------------------------

/**
 * A cached row is written by whichever host probed it last, so after a deploy
 * that adds a capability (`goals`) the correlated cache — which layer two
 * serves WITHOUT a probe — still describes the old adapter. Capabilities are
 * the adapter's, not the probe's: every row is served with today's.
 */
describe("goals: capabilities are the adapter's, not the cache's", () => {
  const withGoals = {
    sessionModelSwitch: "in-session" as const,
    showPlanModeToggle: true,
    reportsContextWindow: true,
    compaction: { type: "native" as const },
    goals: {
      command: "provider" as const,
      actions: ["continue", "clear"] as const,
      continuesAcrossTurns: false
    }
  };
  const pendingWithGoals = (checkedAt: string): ProviderSnapshot =>
    snapshotFor("claude", {
      installed: false,
      version: null,
      status: "unknown",
      message: "Claude provider status has not been checked in this session yet.",
      auth: { status: "unknown" },
      checkedAt,
      capabilities: withGoals
    });

  it("a correlated cached row from before `goals` existed is served with today's capabilities", async () => {
    const stateDir = await mkdtemp(join(tmpdir(), "provider-capabilities-"));
    try {
      // Written by the previous host: a good, correlated row — minus `goals`.
      await writeCache(stateDir, {
        claude: {
          identity: identityFor("claude", { binPath: "/usr/bin/claude" }),
          snapshot: snapshotFor("claude", { version: "2.1.280" })
        }
      });
      await withSeeded(async ({ registry, probe }) => {
        await registry.load();
        const served = registry.get("claude")!;
        assert.equal(served.version, "2.1.280", "the cached row is still the one served");
        assert.equal(served.status, "ready");
        assert.deepEqual(served.capabilities, withGoals, "…with the adapter's capabilities");
        assert.deepEqual(registry.all()[0]?.capabilities, withGoals);
        assert.equal(probe.calls, 0, "no probe was needed to get there");

        // Everything derived from the row keeps them: a turn-time rate-limit
        // update rebuilds the snapshot from the stored one.
        registry.applyUsageLimits("claude", {
          eventId: "e",
          threadId: "t",
          createdAt: "1970-01-01T00:00:00.000Z",
          type: "account.rate-limits.updated",
          payload: { limits: { windows: [{ id: "weekly", kind: "weekly", label: "W", usedPercent: 5 }] } }
        } as unknown as RuntimeEvent);
        assert.deepEqual(registry.get("claude")?.capabilities, withGoals);
      }, { stateDir, pending: pendingWithGoals });
    } finally {
      await rm(stateDir, { recursive: true, force: true, maxRetries: 3 });
    }
  });

  it("the freshest live statement wins: a probe's capabilities replace the seed's", async () => {
    // The probe asks the running adapter itself, so what it reports is the
    // adapter's current word — and a cached row hydrated after it gets that.
    const stateDir = await mkdtemp(join(tmpdir(), "provider-capabilities-"));
    try {
      const probed = {
        ...withGoals,
        goals: { command: "host" as const, actions: ["pause"] as const, continuesAcrossTurns: true }
      };
      await withSeeded(async ({ registry, probe }) => {
        probe.next = snapshotFor("claude", { version: "2.1.281", capabilities: probed });
        await registry.refresh("claude");
        assert.deepEqual(registry.get("claude")?.capabilities, probed);

        await writeCache(stateDir, {
          claude: {
            identity: identityFor("claude", { binPath: "/usr/bin/claude" }),
            snapshot: snapshotFor("claude", { version: "2.1.280" })
          }
        });
        await registry.load();
        assert.deepEqual(registry.get("claude")?.capabilities, probed);
      }, { stateDir, pending: pendingWithGoals });
    } finally {
      await rm(stateDir, { recursive: true, force: true, maxRetries: 3 });
    }
  });
});
