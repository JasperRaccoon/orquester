/**
 * Agent host — the OpenCode adapter (spec §4.5 OpenCode).
 *
 * One `opencode serve` **per (project, pool key)**, shared by the threads that
 * name that pair and ref-counted inside this adapter (§3.2 — a deliberate
 * divergence from T3's per-thread server). HTTP + SSE, every call with a
 * deadline, no cwd on the process: the directory travels per request.
 *
 * **Keyed servers.** A thread runs on its project's GLOBAL server (key
 * `"global"`, the project's launcher env unchanged) unless its start input
 * carries `serverPool: {key, env?, unsetEnv?}` — persisted in the thread's
 * `launch.json` from `CreateHostThreadRequest.serverPool`, so a host started
 * after a restart or a handover puts the resumed thread back on a server with
 * the same key and env. The spec's env is layered over the launcher env of
 * that server only (`server.ts`). Everything per-server here — the thread →
 * server map, recycling, the context-window cache (keyed by URL), each
 * thread's event stream, permission ruleset and session-tool `POST /mcp` —
 * follows the thread's OWN server handle, never "the project's server".
 * Sessions live in the shared data dir, so a cursor made on one key's server
 * resumes on another's. The catalogue probe (`refreshSnapshot`) always reads
 * the global server.
 *
 * Module map for this directory:
 *
 * | File | What it owns |
 * |---|---|
 * | `protocol.ts` | The wire shapes, the handled-event union and the known-ignored allow-list |
 * | `http.ts` | `fetch` client: Basic auth, `?directory=`, deadlines, `isOpenCodeNotFound` |
 * | `sse.ts` | The `GET /event` reader |
 * | `routes.ts` | Every route path and request body, in one place |
 * | `ruleset.ts` | §4.4's rule list and §4.3's decision map |
 * | `state.ts` | Per-thread mutable state, text merging, usage accumulation |
 * | `normalize.ts` | The pure frame → `RuntimeEvent` demux (replayed by the tests) |
 * | `session.ts` | The three completion machines, turns, interrupt, compaction, rollback |
 * | `server.ts` | The ref-counted per-project server pool, and its recycle (agent profile §4.8, `recycleIdleServers` here) |
 * | `snapshot.ts` | `GET /provider` → models + auth + commands + skills |
 * | `cli-inventory.ts` | The machine-level CLI catalogue, for a cwd-less probe, and the models read ahead of a server start |
 * | `context-limits.ts` | The user's autocompact limits, as the server's `limit` overrides |
 * | `history.ts` | A `readThread` snapshot replayed as runtime events (E6) |
 *
 * **`StartSessionInput.home` is deliberately not honoured.** The server is
 * shared by a project's threads (§3.2), and `OPENCODE_DATA` is a property of
 * that one process — so a per-thread account home is not expressible without
 * giving up the sharing. Every OpenCode server therefore runs under the system
 * identity, and a non-`system` home is **refused** rather than silently
 * ignored, so an account selection can never look applied when it is not.
 * There is no OpenCode account family today, so nothing reaches that refusal.
 *
 * No lazy dynamic `import()` anywhere (§8): every import above is static.
 */

import { realpath, stat } from "node:fs/promises";
import { resolve as resolvePath } from "node:path";

import type {
  AdapterCapabilities,
  AgentAdapterId,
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
  ApprovalResponseOptions,
  ForkConversationInput,
  RollbackTarget,
  SendTurnInput,
  SendTurnResult,
  SessionCatalog,
  StartSessionInput
} from "../../adapter.ts";
import { AGENT_HOST_DEADLINES, withDeadline } from "../../support/deadline.ts";
import { spawnProviderChild } from "../../support/spawn.ts";
import { StderrCapture } from "../../support/stderr.ts";
import { OpenCodeThreadSession, parseOpenCodeResume } from "./session.ts";
import { forkOpenCodeSession, OPENCODE_FORK_NO_SESSION } from "./fork.ts";
import { OpenCodeServerPool, type OpenCodeServerHandle } from "./server.ts";
import { meetsMinimumOpenCodeVersion, parseSemver } from "./semver.ts";
import { loadInventoryFromCli } from "./cli-inventory.ts";
import { projectOpenCodeHistory } from "./history.ts";
import {
  OPENCODE_CAPABILITIES,
  buildSnapshot,
  keepNonEmpty,
  loadOpenCodeCatalog,
  loadOpenCodeInventory,
  modelContextLimits,
  pendingSnapshot,
  retainWorkspaceSnapshots,
  unusableSnapshot,
  type OpenCodeInventory
} from "./snapshot.ts";
import { openCodeRoutes, type ProviderListResponse } from "./routes.ts";
import { issueSessionToolsGrant, launchHomeKey } from "../../session-tools/index.ts";
import { openCodeSessionToolsServerName } from "./session-tools.ts";
import { Mutex } from "./util.ts";
// boxes:
import { prepareOpenCodeBoxServer } from "./box-launch.ts";
import { mapHostValue } from "../../boxes/launch-info.ts";
import { opencodeProfilePoolKey } from "../../../session-profiles/manifest/opencode.ts";
import { loadProfileManifest, ProfileLaunchError } from "../profile-manifest.ts";

const ADAPTER_ID: AgentAdapterId = "opencode";
const OPENCODE_REF_ID = "opencode";

/**
 * How long a computed snapshot is served without re-probing. §3.2: snapshots
 * refresh on a slow interval, not per request, and refreshes are serialised so
 * two clients opening Settings cannot run two probes — moving ~5 MB each.
 */
const SNAPSHOT_TTL_MS = 5 * 60_000;

/**
 * `opencode --version` is a cold Bun start like the CLI catalogue probes, not
 * a quick version flag: ~3 s of CPU, measured at 4.6–6 s on a loaded host. The
 * generic 4 s probe window cut it off and the user saw "Could not read an
 * OpenCode version" for a perfectly good install.
 */
const VERSION_PROBE_TIMEOUT_MS = 15_000;

/**
 * The ceiling the host must give this adapter's snapshot probe (E9).
 *
 * Unlike every other provider, OpenCode's catalogue is not on disk: it lives
 * behind a per-project `opencode serve` that a **cold** probe has to start
 * first. That is two phases — spawn to readiness, then the catalogue reads —
 * and each keeps its own deadline inside (`handshakeMs` + `healthMs` in
 * `server.ts`, `authProbeMs`/`probeMs` per call in `loadOpenCodeInventory`).
 * The host's default `authProbeMs` covered the *pair*, so the first probe on a
 * machine measured 10 435 ms against a 10 s window, answered an error, and the
 * user's first visit to Settings showed no OpenCode at all.
 *
 * This is a ceiling for the pathological case, not a target: a warm probe
 * returns in ~20 ms, and a genuinely stuck phase is still cut by that phase's
 * own (much tighter) deadline, so raising this never makes a hang last longer
 * than the step that hangs.
 */
export const OPENCODE_SNAPSHOT_TIMEOUT_MS = AGENT_HOST_DEADLINES.coldSnapshotMs;

interface CachedSnapshot {
  snapshot: ProviderSnapshot;
  at: number;
}

class OpenCodeAdapterImpl implements AgentAdapter {
  readonly id = ADAPTER_ID;
  readonly capabilities: AdapterCapabilities = OPENCODE_CAPABILITIES;

  /** §3.2 layer one. Synchronous, no I/O — see `adapters/pending.ts`. */
  pendingSnapshot(checkedAt: string): ProviderSnapshot {
    return pendingSnapshot(checkedAt);
  }

  private readonly ctx: AdapterContext;
  private readonly pool: OpenCodeServerPool;
  private readonly sessions = new Map<string, OpenCodeThreadSession>();
  private readonly starting = new Map<string, Promise<OpenCodeThreadSession>>();
  private readonly servers = new Map<string, OpenCodeServerHandle>();
  private readonly workspaceSnapshots = new Map<string, WorkspaceSnapshot>();
  private readonly snapshotLock = new Mutex();
  private readonly queue: RuntimeEvent[] = [];
  private queueWaiters: (() => void)[] = [];
  private cachedSnapshot: CachedSnapshot | undefined;
  /**
   * `opencode --version` is a Bun cold start (~1–2 s) and the binary does not
   * change between refreshes, so it is cached for the same window as the
   * snapshot. Re-spawning it on every probe was a large part of E9's budget.
   */
  private cachedVersion:
    | { value: { installed: boolean; version: string | null }; at: number }
    | undefined;
  /** The machine-level CLI catalogue: three Bun spawns and several MB (E9). */
  private cachedCliInventory: { value: OpenCodeInventory; at: number } | undefined;
  /**
   * The binary the caches above were filled from (`realpath:mtime:size`). An
   * `npm update -g opencode-ai` rewrites the file in place, and the daemon's
   * post-update refresh must re-probe rather than be answered from the TTL.
   */
  private cachedBinSignature: string | null | undefined;
  /**
   * `provider/model → limit.context`, per SERVER (§7.6's denominator). Keyed
   * on the server URL, so the project's threads share one `GET /provider`
   * rather than each paying for the catalogue, and a restarted server (new
   * port) is a new key rather than a stale map.
   */
  private readonly contextLimits = new Map<string, Promise<Map<string, number>>>();
  private binPath: string | undefined;
  private stopped = false;
  /**
   * Agent profile §4.8 — server recycling. Each live session's start input,
   * so a thread whose idle session a recycle let go of can be told apart and,
   * as a backstop, brought back by `sendTurn` (`recycled`).
   */
  private readonly startInputs = new Map<string, StartSessionInput>();
  private readonly recycled = new Map<string, StartSessionInput>();
  /**
   * Servers (`serverIdOf`) that were busy when a recycle was asked for:
   * recycled once, when idle.
   */
  private readonly recyclePending = new Map<string, ServerRef>();
  /** Servers with a re-check scheduled, so a burst of events costs one check. */
  private readonly recycleScheduled = new Set<string>();
  /**
   * Per thread: client operations running outside the prompt lock (`readThread`,
   * and the start that brings a recycled thread back) — work a recycle must not
   * stop the server under.
   */
  private readonly inFlight = new Map<string, number>();

  constructor(ctx: AdapterContext) {
    this.ctx = ctx;
    this.pool = new OpenCodeServerPool({
      onRelease: (projectDir, poolKey) => this.scheduleRecycleCheck({ projectDir, poolKey }),
      logger: ctx.logger,
      resolveBin: () => this.resolveBin(),
      buildEnv: ({ projectDir }) =>
        ctx.buildEnv({
          // The server is shared by a project's threads, so it is stamped with
          // the project rather than any one thread's session id. The host
          // resolves the project's launcher env from `projectPath`; the
          // `project:<dir>` thread id is the older convention it still
          // honours, kept here so this works either way.
          //
          // `projectPath` is passed through a SPREAD on purpose: the field is
          // additive on `AdapterContext.buildEnv` and lands with W1's change,
          // and a spread is not subject to excess-property checking — so this
          // compiles against both shapes and needs no follow-up edit.
          ...{ projectPath: projectDir },
          threadId: `project:${projectDir}`,
          home: { kind: "system", path: process.env.HOME ?? "/" }
        }),
      ...(ctx.autoCompactLimits !== undefined ? { autoCompactLimits: ctx.autoCompactLimits } : {}),
      signal: ctx.signal,
      onStderr: (projectDir, line, poolKey) => {
        // A shared server's stderr belongs to no single thread, so it is
        // logged rather than injected into an arbitrary timeline. It is
        // already ANSI-stripped, classified and REDACTED by `StderrCapture`.
        if (line.class === "error") {
          ctx.logger.error("opencode server stderr", { projectDir, poolKey, line: line.text });
        } else {
          ctx.logger.warn("opencode server stderr", { projectDir, poolKey, line: line.text });
        }
      }
    });
    ctx.signal.addEventListener(
      "abort",
      () => {
        // `stopAll` awaits every session's `stop()`, and a `stop()` can reject
        // (an abort RPC, a settle write). Unhandled here it becomes a host-wide
        // unhandled rejection on the shutdown path — exactly when the host can
        // least afford one.
        void this.stopAll().catch((error: unknown) => {
          ctx.logger.warn("opencode stopAll failed during shutdown", {
            error: error instanceof Error ? error.message : String(error)
          });
        });
      },
      { once: true }
    );
  }

  // -- events --------------------------------------------------------------

  /**
   * The adapter's canonical event stream. One consumer: the host's ingestion.
   * Backed by an unbounded FIFO so a slow consumer can never make the SSE pump
   * drop a frame — the ingestion layer (§5.6) is what batches.
   */
  get events(): AsyncIterable<RuntimeEvent> {
    const self = this;
    return {
      async *[Symbol.asyncIterator](): AsyncGenerator<RuntimeEvent> {
        for (;;) {
          while (self.queue.length > 0) {
            yield self.queue.shift()!;
          }
          if (self.stopped) {
            return;
          }
          // The consumer has taken every event: a recycle deferred only
          // because its threads' events were still undelivered can go now.
          for (const server of self.recyclePending.values()) {
            self.scheduleRecycleCheck(server);
          }
          await new Promise<void>((resolve) => {
            self.queueWaiters.push(resolve);
          });
        }
      }
    };
  }

  private emit(event: RuntimeEvent): void {
    this.queue.push(event);
    const waiters = this.queueWaiters;
    this.queueWaiters = [];
    for (const waiter of waiters) {
      waiter();
    }
    if (this.recyclePending.size > 0) {
      this.scheduleRecycleCheck(this.servers.get(event.threadId));
    }
  }

  // -- server recycling (agent profile §4.8) ------------------------------

  /**
   * `POST /opencode/recycle-idle`: `opencode serve` reads its global config
   * once, at start, so after the agent profile writes OpenCode config every
   * server has to be restarted before a turn sees it. Each project's server is
   * stopped now when nothing runs on it — every session on it idle
   * (`isIdleForRecycle`), no probe or session start holding it, none of its
   * threads' events still undelivered. Its threads' sessions are let go of
   * silently (`detachForRecycle`: no `session.exited`, cursor untouched), and
   * each thread's next turn starts a fresh server through the host's usual
   * `ensureSession`. A server with work running is marked instead and recycled
   * ONCE, the first time it is found idle afterwards (re-checked after its
   * events, a released reference and each operation's end); running turns are
   * never disturbed.
   *
   * `recycled` counts servers stopped by this call, `deferred` the ones marked.
   *
   * `input.poolKey` narrows the call to the servers of that key (every
   * project's) — a keyed server's own config changed, nobody else's. Without
   * it every server of every key is recycled, as before keys existed.
   */
  async recycleIdleServers(input?: { poolKey?: string }): Promise<{ recycled: number; deferred: number }> {
    if (this.stopped || this.ctx.signal.aborted) {
      return { recycled: 0, deferred: 0 };
    }
    const poolKey = input?.poolKey;
    let recycled = 0;
    let deferred = 0;
    const stops: Promise<void>[] = [];
    const targets = new Map<string, ServerRef>();
    for (const server of [...this.pool.servers(), ...this.recyclePending.values()]) {
      if (poolKey === undefined || server.poolKey === poolKey) {
        targets.set(serverIdOf(server), { projectDir: server.projectDir, poolKey: server.poolKey });
      }
    }
    for (const [id, server] of targets) {
      const outcome = this.tryRecycle(server);
      if (outcome === "busy") {
        deferred += 1;
        this.recyclePending.set(id, server);
        continue;
      }
      this.recyclePending.delete(id);
      if (outcome !== null) {
        recycled += 1;
        stops.push(outcome);
      }
    }
    if (recycled > 0 || deferred > 0) {
      this.ctx.logger.info("opencode servers recycled for a config change", { recycled, deferred });
    }
    await Promise.all(stops);
    return { recycled, deferred };
  }

  /**
   * Recycle this (project, key)'s server if nothing runs on it —
   * synchronously, so no turn can be admitted between the check and the
   * let-go. The stop it starts, `"busy"` when something runs, null when no
   * such server runs. The project's servers of other keys are not looked at.
   */
  private tryRecycle(target: ServerRef): Promise<void> | "busy" | null {
    const { projectDir, poolKey } = target;
    if (this.pool.isStarting(projectDir, poolKey)) {
      // It may have read the config before the write: recycle it once it is up and idle.
      return "busy";
    }
    if (!this.pool.isWarm(projectDir, poolKey)) {
      return null;
    }
    const onServer = [...this.sessions].filter(([threadId]) => {
      const server = this.servers.get(threadId);
      return server?.projectDir === projectDir && server.poolKey === poolKey;
    });
    const threadIds = new Set(onServer.map(([threadId]) => threadId));
    if (
      // A reference no idle session accounts for: a probe, or a session starting.
      this.pool.refCount(projectDir, poolKey) !== onServer.length ||
      onServer.some(([threadId, session]) => !session.isIdleForRecycle() || this.inFlight.has(threadId)) ||
      // The host has not taken the thread's latest events yet (a turn's end).
      this.queue.some((event) => threadIds.has(event.threadId))
    ) {
      return "busy";
    }
    const url = this.pool
      .list()
      .find((server) => server.projectDir === projectDir && server.poolKey === poolKey)?.url;
    for (const [threadId, session] of onServer) {
      const input = this.startInputs.get(threadId);
      if (!session.detachForRecycle()) {
        // Cannot happen after the check above; never stop a server under a live session.
        return "busy";
      }
      if (input !== undefined) {
        this.recycled.set(threadId, { ...input, resumeCursor: session.resumeCursor });
      }
    }
    if (url !== undefined) {
      this.contextLimits.delete(url);
    }
    return this.pool.recycle(projectDir, poolKey) ?? "busy";
  }

  /** Re-check a deferred recycle once the current burst of work has run (never a timer). */
  private scheduleRecycleCheck(server: ServerRef | undefined): void {
    if (server === undefined) {
      return;
    }
    const id = serverIdOf(server);
    const target: ServerRef = { projectDir: server.projectDir, poolKey: server.poolKey };
    if (this.stopped || !this.recyclePending.has(id) || this.recycleScheduled.has(id)) {
      return;
    }
    this.recycleScheduled.add(id);
    void new Promise<void>((resolve) => setImmediate(resolve))
      .then(async () => {
        this.recycleScheduled.delete(id);
        if (this.stopped || !this.recyclePending.has(id)) {
          return;
        }
        const outcome = this.tryRecycle(target);
        if (outcome === "busy") {
          return;
        }
        this.recyclePending.delete(id);
        if (outcome !== null) {
          this.ctx.logger.info("opencode server recycled once idle", target);
          await outcome;
        }
      })
      .catch((error: unknown) => {
        this.ctx.logger.warn("opencode deferred server recycle failed", {
          ...target,
          error: error instanceof Error ? error.message : String(error)
        });
      });
  }

  // -- binary --------------------------------------------------------------

  private async resolveBin(): Promise<string> {
    if (this.binPath !== undefined) {
      return this.binPath;
    }
    const resolved = await this.ctx.resolveBin(OPENCODE_REF_ID);
    if (resolved === null || resolved.length === 0) {
      throw new Error("OpenCode is not installed: no `opencode` binary on the session PATH.");
    }
    this.binPath = resolved;
    return resolved;
  }

  /**
   * `opencode --version`, bounded, never a shell, and cached for the TTL. A
   * read that found no version is never cached, and never replaces the one the
   * same binary answered before: a slow start is not a downgrade.
   */
  private async probeVersion(): Promise<{ installed: boolean; version: string | null }> {
    const cached = this.cachedVersion;
    if (cached !== undefined && Date.now() - cached.at < SNAPSHOT_TTL_MS) {
      return cached.value;
    }
    const probed = await this.probeVersionUncached();
    if (probed.installed && probed.version === null) {
      return cached?.value.version != null ? cached.value : probed;
    }
    this.cachedVersion = { value: probed, at: Date.now() };
    return probed;
  }

  /** `realpath:mtime:size` of the resolved binary; `null` when there is none. */
  private async binSignature(): Promise<string | null> {
    try {
      const real = await realpath(await this.resolveBin());
      const stats = await stat(real);
      return `${real}:${Math.trunc(stats.mtimeMs)}:${stats.size}`;
    } catch {
      return null;
    }
  }

  private async probeVersionUncached(): Promise<{ installed: boolean; version: string | null }> {
    let bin: string;
    try {
      bin = await this.resolveBin();
    } catch {
      return { installed: false, version: null };
    }
    const probeEnv = this.ctx.buildEnv({
      threadId: "probe",
      home: { kind: "system", path: process.env.HOME ?? "/" }
    });
    const child = spawnProviderChild({
      command: bin,
      args: ["--version"],
      env: probeEnv,
      cwd: this.ctx.tmpDir()
    });
    let stdout = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk: string) => {
      stdout = `${stdout}${chunk}`.slice(0, 4096);
    });
    // Home-redacted like every other capture (S1 #4): this tail reaches a log
    // line on a failed probe, and a host path in a log is a path off the host.
    const stderr = new StderrCapture({ homeDirs: [probeEnv.HOME ?? ""] });
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk: string) => {
      stderr.push(chunk);
    });
    try {
      await withDeadline(child.exited, {
        label: "opencode --version",
        timeoutMs: VERSION_PROBE_TIMEOUT_MS,
        onTimeout: () => void child.kill().catch(() => undefined)
      });
    } catch (error) {
      this.ctx.logger.warn("opencode --version probe failed", {
        error: error instanceof Error ? error.message : String(error),
        stderr: stderr.excerpt()
      });
      return { installed: true, version: null };
    }
    const parsed = parseSemver(stdout);
    return {
      installed: true,
      version: parsed === null ? null : `${parsed.major}.${parsed.minor}.${parsed.patch}`
    };
  }

  // -- snapshot ------------------------------------------------------------

  /**
   * One call, not two (§4.1). Probes **never authenticate** and never open a
   * real session: the whole inventory comes off `GET /provider` and friends on
   * a server this adapter may already be running for the project.
   *
   * The gate runs on **both** `opencode --version` and the server's own health
   * response, because an already-running server can be older than the binary
   * on PATH (§3.2).
   */
  async refreshSnapshot(input?: { cwd?: string }): Promise<ProviderSnapshot> {
    return await this.snapshotLock.run(async () => {
      const cwd = input?.cwd === undefined ? undefined : resolvePath(input.cwd);
      const binSignature = await this.binSignature();
      if (binSignature !== this.cachedBinSignature) {
        this.cachedBinSignature = binSignature;
        this.cachedSnapshot = undefined;
        this.cachedVersion = undefined;
        this.cachedCliInventory = undefined;
      }
      const cached = this.cachedSnapshot;
      const fresh = cached !== undefined && Date.now() - cached.at < SNAPSHOT_TTL_MS;
      // A cwd already present is never re-probed (§4.6.4).
      if (fresh && (cwd === undefined || this.workspaceSnapshots.has(cwd))) {
        return cached.snapshot;
      }

      const checkedAt = this.ctx.clock.nowIso();
      const probe = await this.probeVersion();
      if (!probe.installed) {
        const snapshot = unusableSnapshot({ installed: false, version: null, checkedAt });
        this.cachedSnapshot = { snapshot, at: Date.now() };
        return snapshot;
      }
      if (!meetsMinimumOpenCodeVersion(probe.version)) {
        const snapshot = unusableSnapshot({
          installed: true,
          version: probe.version,
          checkedAt
        });
        // An unread version is retried by the next refresh, not served for the TTL.
        if (probe.version !== null) {
          this.cachedSnapshot = { snapshot, at: Date.now() };
        }
        return snapshot;
      }

      if (cwd === undefined) {
        // §4.5 "Catalogue fallbacks": with no project directory there is no
        // server to start, so the machine-level catalogue comes from the CLI.
        // Without this the host's background refresh — which never carries a
        // cwd — would leave the OpenCode card with no models and unknown auth
        // until a thread opened.
        const snapshot = await this.machineSnapshotFromCli({
          version: probe.version,
          checkedAt,
          previous: cached?.snapshot
        });
        this.cachedSnapshot = { snapshot, at: Date.now() };
        return snapshot;
      }

      // E9: the cold probe measured 10 435 ms against the host's 10 s budget,
      // so the user's FIRST visit to Settings showed no OpenCode at all. Two
      // things fixed that, and both are load-bearing:
      //
      //  1. the four catalogue reads are CONCURRENT (`loadOpenCodeInventory`),
      //     which alone brought a cold probe to ~7.4 s and a warm one to ~20 ms;
      //  2. the two phases are budgeted SEPARATELY — waiting for the server to
      //     report ready (`handshakeMs` + `healthMs`, inside the pool) and then
      //     reading the catalogue (`authProbeMs`/`probeMs` per call) — and the
      //     host gives this probe `OPENCODE_SNAPSHOT_TIMEOUT_MS` to cover both
      //     rather than the auth window that covered neither.
      //
      // The CLI inventory is deliberately NOT used here as a fast path: it and
      // `opencode serve` open the same SQLite database, and running them
      // together makes the server fail to start with `database is locked` —
      // measured, not theorised. It stays where it is needed and safe: the
      // cwd-less probe, which starts no server at all.
      //
      // The pool is keyed on the PROJECT dir, resolved the same way a session
      // keys it (R4 #6) — a probe and a thread in one project must never end up
      // starting two servers because one spelled the path differently. The
      // probe reads the GLOBAL server: the catalogue is the project's, not a
      // keyed thread's.
      const projectDir = projectDirFor({ cwd });
      const cold = !this.pool.isWarm(projectDir);
      let server: OpenCodeServerHandle | undefined;
      try {
        const startedAt = Date.now();
        server = await this.pool.acquire(projectDir);
        if (cold) {
          this.ctx.logger.info("opencode snapshot started a server", {
            projectDir,
            readyMs: Date.now() - startedAt
          });
        }
        const inventory = await loadOpenCodeInventory(server.client(cwd));
        const merged = this.mergeInventory(inventory, cached?.snapshot);
        const workspace: WorkspaceSnapshot = {
          cwd,
          checkedAt,
          slashCommands: merged.slashCommands,
          skills: merged.skills
        };
        this.workspaceSnapshots.delete(cwd);
        this.workspaceSnapshots.set(cwd, workspace);
        const snapshot = buildSnapshot({
          version: server.version,
          checkedAt,
          inventory,
          contextMaximums: server.contextMaximums,
          workspaceSnapshots: retainWorkspaceSnapshots(this.workspaceSnapshots)
        });
        snapshot.slashCommands = merged.slashCommands;
        snapshot.skills = merged.skills;
        this.cachedSnapshot = { snapshot, at: Date.now() };
        return snapshot;
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        this.ctx.logger.warn("opencode snapshot probe failed", { cwd, error: message });
        const snapshot =
          cached?.snapshot !== undefined
            ? { ...cached.snapshot, checkedAt, status: "degraded" as const, message }
            : unusableSnapshot({
                installed: true,
                version: probe.version,
                checkedAt,
                message,
                status: "error"
              });
        this.cachedSnapshot = { snapshot, at: Date.now() };
        return snapshot;
      } finally {
        server?.release();
      }
    });
  }

  /**
   * The machine-level snapshot, from the CLI rather than from a server
   * (§4.5 "Catalogue fallbacks"). The probe runs in the appdir tmp dir on
   * purpose: `opencode` walks **up** from its cwd for project config, and a
   * directory with none is what makes this catalogue machine-level.
   *
   * A failure never blanks a good snapshot (§4.6.4) — it degrades the status
   * and keeps the last models, commands and skills.
   */
  private async machineSnapshotFromCli(input: {
    version: string | null;
    checkedAt: string;
    previous: ProviderSnapshot | undefined;
  }): Promise<ProviderSnapshot> {
    const { version, checkedAt, previous } = input;
    try {
      const cachedInventory = this.cachedCliInventory;
      let inventory: OpenCodeInventory;
      if (cachedInventory !== undefined && Date.now() - cachedInventory.at < SNAPSHOT_TTL_MS) {
        inventory = cachedInventory.value;
      } else {
        const bin = await this.resolveBin();
        inventory = await loadInventoryFromCli({
          bin,
          cwd: this.ctx.tmpDir(),
          env: this.ctx.buildEnv({
            threadId: "probe",
            home: { kind: "system", path: process.env.HOME ?? "/" }
          }),
          logger: this.ctx.logger,
          signal: this.ctx.signal
        });
        this.cachedCliInventory = { value: inventory, at: Date.now() };
      }
      const snapshot = buildSnapshot({
        version: version ?? "0.0.0",
        checkedAt,
        inventory,
        ...(this.workspaceSnapshots.size > 0
          ? { workspaceSnapshots: retainWorkspaceSnapshots(this.workspaceSnapshots) }
          : {})
      });
      // The CLI has no `command.list` equivalent, so a machine-level probe
      // keeps whatever commands the last server-backed probe found.
      snapshot.slashCommands = keepNonEmpty(snapshot.slashCommands, previous?.slashCommands);
      snapshot.skills = keepNonEmpty(snapshot.skills, previous?.skills);
      return snapshot;
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.ctx.logger.warn("opencode CLI inventory failed", { error: message });
      if (previous !== undefined) {
        return { ...previous, installed: true, version, checkedAt, status: "degraded", message };
      }
      return unusableSnapshot({
        installed: true,
        version,
        checkedAt,
        message,
        status: "error"
      });
    }
  }

  private mergeInventory(
    inventory: OpenCodeInventory,
    previous: ProviderSnapshot | undefined
  ): { slashCommands: ProviderSnapshot["slashCommands"]; skills: ProviderSnapshot["skills"] } {
    const built = buildSnapshot({
      version: previous?.version ?? "0.0.0",
      checkedAt: this.ctx.clock.nowIso(),
      inventory
    });
    return {
      slashCommands: keepNonEmpty(built.slashCommands, previous?.slashCommands),
      skills: keepNonEmpty(built.skills, previous?.skills)
    };
  }

  // -- sessions ------------------------------------------------------------

  listSessions(): ProviderSession[] {
    return [...this.sessions.values()].map((session) => session.session);
  }

  hasSession(threadId: string): boolean {
    return this.sessions.has(threadId);
  }

  async startSession(input: StartSessionInput): Promise<ProviderSession> {
    const existing = this.starting.get(input.threadId);
    if (existing !== undefined) {
      const session = await existing;
      return session.session;
    }
    const live = this.sessions.get(input.threadId);
    if (live !== undefined) {
      // One live session per thread (§3.1): a restart stops the old one first,
      // so a resume cursor is never advanced by two processes.
      await live.stop({ reason: "restarted", hostInitiated: true });
    }
    // A thread a server recycle let go of comes back through here like any
    // other start: the host hands in the binding's cursor.
    this.recycled.delete(input.threadId);

    const start = this.doStartSession(input).finally(() => {
      this.starting.delete(input.threadId);
    });
    this.starting.set(input.threadId, start);
    const session = await start;
    return session.session;
  }

  private async doStartSession(input: StartSessionInput): Promise<OpenCodeThreadSession> {
    if (input.home.kind !== "system") {
      // Refuse rather than drop: see the module header. A shared server has one
      // `OPENCODE_DATA`, so honouring a per-thread home is not possible while
      // the project's threads share a process.
      throw new Error(
        `OpenCode runs one server per project under the system identity, so it cannot bind the '${input.home.kind}' account home. Use the system identity for OpenCode threads.`
      );
    }
    await assertProfileServerPool(input);
    // boxes: a box project's directory is named as the box knows it (identity on a POSIX box).
    const cwd = input.box !== undefined ? mapHostValue(input.box.paths, resolvePath(input.cwd)) : resolvePath(input.cwd);
    // The SERVER is keyed by the project and the thread's pool key (global
    // unless its launch config names one); the thread's own `cwd` still
    // travels per request as the client-level `directory` (§4.5 "there is no
    // cwd on the process"), so a subdirectory thread shares the project's
    // server while still scoping every call to itself.
    // boxes (spec 2026-10-19 §8.5): the project's server runs in its box (API-key logins only).
    const boxServer =
      input.box !== undefined
        ? await prepareOpenCodeBoxServer({
            context: this.ctx,
            start: { ...input, box: input.box },
            hostEnv: this.ctx.buildEnv({
              ...{ projectPath: projectDirFor(input) },
              threadId: `project:${projectDirFor(input)}`,
              home: { kind: "system", path: process.env.HOME ?? "/" }
            })
          })
        : undefined;
    let server: OpenCodeServerHandle;
    try {
      server = await this.pool.acquire(projectDirFor(input), input.serverPool, boxServer);
    } catch (error) {
      await boxServer?.launch.close();
      throw error;
    }
    this.servers.set(input.threadId, server);
    let sessionToolsGrant: { revoke(): void } | undefined;
    try {
      // Resolved BEFORE the session starts so the meter has its denominator
      // from the first `step-finish`: a window that arrives late is exactly the
      // on/off flicker §7.6 forbids, because the client keeps only the latest
      // reading.
      const contextLimits = await this.modelContextLimits(server, cwd);
      // Design 2026-10-14 §1.2: the thread's own credential, registered on the
      // shared server under the thread's own name (`session-tools.ts`). This
      // issue revokes the thread's previous one; the session revokes this.
      const tools = await issueSessionToolsGrant(this.ctx, input.threadId, {
        agent: "opencode",
        home: launchHomeKey(input.home),
        project: input.projectPath ?? input.cwd
      });
      const grant = tools.grant;
      sessionToolsGrant = grant;
      // boxes: the thread's own session-tool server is a local one in the box, behind the bridge.
      const sessionToolsBridge =
        boxServer !== undefined && grant !== undefined
          ? await boxServer.launch.bridgeHttp(openCodeSessionToolsServerName(input.threadId), grant.url, {
              Authorization: grant.authorization
            })
          : undefined;
      const session = await OpenCodeThreadSession.start(
        {
          // boxes: attachments are copied into the box and named by their box path.
          ctx: boxServer !== undefined ? boxServer.launch.adapterContext(this.ctx) : this.ctx,
          emit: (event) => this.emit(event),
          onClosed: (threadId) => {
            this.sessions.delete(threadId);
            this.servers.delete(threadId);
            this.startInputs.delete(threadId);
            void boxServer?.launch.close();
          }
        },
        {
          threadId: input.threadId,
          cwd,
          ...(input.title !== undefined ? { title: input.title } : {}),
          modelSelection: input.modelSelection,
          runtimeMode: input.runtimeMode,
          ...(input.resumeCursor !== undefined ? { resumeCursor: input.resumeCursor } : {}),
          ...(input.requireResume ? { requireResume: true } : {}),
          contextLimits,
          server,
          // The isolation rules whenever the host has session tools — this
          // thread's own grant may have failed, its co-tenants' did not.
          isolateSessionTools: this.ctx.sessionTools !== undefined,
          // §12.1: denied with or without the thread's own grant.
          deniedMcpServers: tools.prepared?.deny ?? [],
          ...(grant !== undefined
            ? {
                sessionTools: {
                  serverName: openCodeSessionToolsServerName(input.threadId),
                  url: grant.url,
                  authorization: grant.authorization,
                  instructions: grant.prepared.instructions,
                  deny: grant.prepared.deny,
                  names: grant.prepared.names,
                  revoke: grant.revoke,
                  ...(sessionToolsBridge !== undefined
                    ? { bridge: { command: [sessionToolsBridge.command, ...sessionToolsBridge.args] } }
                    : {})
                }
              }
            : {})
        }
      );
      this.sessions.set(input.threadId, session);
      this.startInputs.set(input.threadId, input);
      // §4.6.4: the per-cwd catalogue refresh is forked so it never delays the
      // turn that follows. boxes: never for a box project (its server is the box's).
      if (boxServer === undefined) void this.refreshSnapshot({ cwd }).catch(() => undefined);
      return session;
    } catch (error) {
      sessionToolsGrant?.revoke();
      server.release();
      this.servers.delete(input.threadId);
      await boxServer?.launch.close();
      throw error;
    }
  }

  /**
   * The server's `provider/model → limit.context` map, one read per server.
   *
   * A failure resolves to an EMPTY map rather than rejecting: a missing
   * denominator degrades the meter to a bare token count, and a catalogue read
   * must never be the reason a thread fails to open.
   */
  private async modelContextLimits(
    server: OpenCodeServerHandle,
    cwd: string
  ): Promise<Map<string, number>> {
    const cached = this.contextLimits.get(server.url);
    if (cached !== undefined) {
      return await cached;
    }
    const pending = server
      .client(cwd)
      .get<ProviderListResponse>(openCodeRoutes.providers, {
        timeoutMs: AGENT_HOST_DEADLINES.authProbeMs
      })
      .then((providers) => modelContextLimits(providers ?? { all: [], connected: [] }))
      .catch((error: unknown) => {
        this.ctx.logger.warn("opencode context-window catalogue read failed", {
          url: server.url,
          error: error instanceof Error ? error.message : String(error)
        });
        // Not cached as a failure: the next thread on this server tries again.
        this.contextLimits.delete(server.url);
        return new Map<string, number>();
      });
    this.contextLimits.set(server.url, pending);
    return await pending;
  }

  /**
   * §4.1 "Lazy recovery": a turn on a thread with no live session starts one
   * from the persisted cursor first. A crashed, OOM-killed or restarted
   * session is indistinguishable from a fresh one.
   */
  async sendTurn(input: SendTurnInput): Promise<SendTurnResult> {
    let session = this.sessions.get(input.threadId);
    const recycled = this.recycled.get(input.threadId);
    if (session === undefined && recycled !== undefined) {
      // Backstop for agent profile §4.8: the host's `ensureSession` restarts a
      // thread a recycle let go of, and nothing it awaits sits between that
      // and this call — but should a turn ever arrive first, it brings the
      // session back from where the recycle left it rather than failing.
      await this.startSession(recycled);
      session = this.sessions.get(input.threadId);
    }
    if (session === undefined) {
      throw new Error(
        `OpenCode has no live session for thread ${input.threadId}; start one first.`
      );
    }
    if (input.continuation === true && input.input.trim().length === 0) {
      // §4.1: promptless continuation is validated, not assumed — OpenCode
      // does not declare `promptlessTurnContinuation`.
      throw new Error("OpenCode does not support a continuation turn with no prompt.");
    }
    try {
      return await session.sendTurn(input);
    } finally {
      this.noteSettled(input.threadId);
    }
  }

  /**
   * An operation that held the session's prompt lock ended: a recycle
   * deferred behind it may go now (the lock's release emits no event).
   */
  private noteSettled(threadId: string): void {
    if (this.recyclePending.size > 0) {
      this.scheduleRecycleCheck(this.servers.get(threadId));
    }
  }

  async interruptTurn(threadId: string, turnId?: string): Promise<void> {
    try {
      await this.sessions.get(threadId)?.interruptTurn(turnId);
    } finally {
      this.noteSettled(threadId);
    }
  }

  async respondToApproval(
    threadId: string,
    requestId: string,
    decision: ApprovalDecision,
    options?: ApprovalResponseOptions
  ): Promise<void> {
    const session = this.require(threadId);
    await session.respondToApproval(requestId, decision, options);
  }

  async respondToUserInput(
    threadId: string,
    requestId: string,
    answers: Record<string, unknown>
  ): Promise<void> {
    const session = this.require(threadId);
    await session.respondToUserInput(requestId, answers);
  }

  async compact(threadId: string): Promise<void> {
    await this.withSession(threadId, (session) => session.compact());
  }

  /**
   * The live thread's own catalog: `/command` and `/skill` of the server IT runs on (a profile
   * thread's keyed server reads the profile's config dir), scoped to its cwd — never the global
   * server the snapshot probe reads. `null` without a live session or when neither read answered.
   */
  async sessionCatalog(threadId: string): Promise<SessionCatalog | null> {
    const server = this.servers.get(threadId);
    const input = this.startInputs.get(threadId);
    if (server === undefined || input === undefined || !this.sessions.has(threadId)) return null;
    return await loadOpenCodeCatalog(server.client(resolvePath(input.cwd)));
  }

  async readThread(threadId: string): Promise<ThreadSnapshot> {
    return await this.withSession(threadId, (session) => session.readThread());
  }

  /**
   * E6: replay a conversation this host never saw.
   *
   * A thread adopted from an upstream `ses_…` has no `events.ndjson` behind
   * it — the transcript lives only in OpenCode's own store, which
   * `readThread` already reads. Pure and synchronous: the snapshot is the
   * only input, so the host decides when to call it and pays no I/O here.
   *
   * Optional on `AgentAdapter` and not yet declared there (W1 owns the seam),
   * so it is a plain public method; nothing breaks when the declaration lands.
   */
  projectHistory(snapshot: ThreadSnapshot): RuntimeEvent[] {
    return projectOpenCodeHistory(snapshot, {
      eventId: () => this.ctx.ids.eventId(),
      nowIso: () => this.ctx.clock.nowIso()
    });
  }

  /**
   * §4.1 two-phase rollback: `assertRollbackSupported` runs before anything is
   * touched. OpenCode **can** roll back (by forking, never by
   * `session.revert`), so the only refusal here is a missing session; with
   * `target` the session itself cuts at the named turn, and refuses an id it
   * cannot find (§5.5, `RollbackTarget`).
   */
  async rollbackThread(
    threadId: string,
    numTurns: number,
    target?: RollbackTarget
  ): Promise<ProviderSession> {
    return await this.withSession(threadId, async (session) => {
      if (!Number.isInteger(numTurns) || numTurns <= 0) {
        throw new Error("OpenCode rollback needs a positive number of turns.");
      }
      await session.rollbackThread(numTurns, target);
      return session.session;
    });
  }

  /**
   * Thread lineage (spec 2026-10-14 §6): `POST /session/:id/fork` on the
   * child's server (`fork.ts`) — the source's too unless their pool keys
   * differ, and either way the session store behind it is the same.
   * A live source session is only read — its current upstream session and
   * its rewinds' id map — never re-pointed.
   */
  async forkConversation(input: ForkConversationInput): Promise<{ resumeCursor: unknown }> {
    if (input.home.kind !== "system") {
      throw new Error(
        `OpenCode runs one server per project under the system identity, so it cannot bind the '${input.home.kind}' account home.`
      );
    }
    await assertProfileServerPool(input);
    const live = this.sessions.get(input.sourceThreadId);
    const saved = live === undefined ? parseOpenCodeResume(input.sourceResumeCursor) : undefined;
    const cut = input.cut.firstRemovedTurnId;
    const source = live?.forkSource(cut) ?? {
      sessionId: saved?.sessionId ?? null,
      messageId: saved?.forkedMessageIds?.find(([id]) => id === cut)?.[1] ?? cut
    };
    if (source.sessionId === null) {
      throw new Error(OPENCODE_FORK_NO_SESSION);
    }
    // boxes: a box parent's session store is the box's: the fork runs on the box's server.
    const directory = input.box !== undefined ? mapHostValue(input.box.paths, resolvePath(input.cwd)) : resolvePath(input.cwd);
    const boxServer =
      input.box !== undefined
        ? await prepareOpenCodeBoxServer({
            context: this.ctx,
            start: { threadId: input.threadId, home: input.home, cwd: input.cwd, box: input.box, ...(input.profile !== undefined ? { profile: input.profile } : {}) },
            hostEnv: this.ctx.buildEnv({
              ...{ projectPath: projectDirFor(input) },
              threadId: `project:${projectDirFor(input)}`,
              home: { kind: "system", path: process.env.HOME ?? "/" }
            })
          })
        : undefined;
    // On the CHILD's server: the session store is shared by every key's
    // server, so the fork is visible wherever the child then resumes it.
    let server: OpenCodeServerHandle;
    try {
      server = await this.pool.acquire(projectDirFor(input), input.serverPool, boxServer);
    } finally {
      // The pool keeps what it started with; this launch's own registrations end here.
      await boxServer?.launch.close();
    }
    try {
      const sessionId = await forkOpenCodeSession({
        client: server.client(directory),
        sourceSessionId: source.sessionId,
        firstRemovedMessageId: source.messageId,
        directory
      });
      return { resumeCursor: { schemaVersion: 1, sessionId } };
    } finally {
      server.release();
    }
  }

  async stopSession(threadId: string): Promise<void> {
    // A thread a recycle let go of has no session to stop; forget how to bring it back.
    this.recycled.delete(threadId);
    await this.sessions.get(threadId)?.stop({ reason: "stopped by host", hostInitiated: true });
  }

  async stopAll(): Promise<void> {
    this.recyclePending.clear();
    this.recycled.clear();
    const sessions = [...this.sessions.values()];
    await Promise.all(
      sessions.map(async (session) =>
        session.stop({ reason: "host is shutting down", hostInitiated: true })
      )
    );
    await this.pool.stopAll();
    this.stopped = true;
    const waiters = this.queueWaiters;
    this.queueWaiters = [];
    for (const waiter of waiters) {
      waiter();
    }
  }

  /**
   * Runs `op` on the thread's live session. A thread whose idle session a
   * server recycle let go of (agent profile §4.8) is brought back first, as
   * `sendTurn`'s backstop does. The whole call counts
   * as work in flight, so a recycle defers rather than stopping the server
   * under it, and re-checks once it ends.
   */
  private async withSession<T>(threadId: string, op: (session: OpenCodeThreadSession) => Promise<T>): Promise<T> {
    this.inFlight.set(threadId, (this.inFlight.get(threadId) ?? 0) + 1);
    try {
      const recycled = this.recycled.get(threadId);
      if (!this.sessions.has(threadId) && recycled !== undefined) {
        await this.startSession(recycled);
      }
      return await op(this.require(threadId));
    } finally {
      const left = (this.inFlight.get(threadId) ?? 1) - 1;
      if (left > 0) {
        this.inFlight.set(threadId, left);
      } else {
        this.inFlight.delete(threadId);
      }
      this.noteSettled(threadId);
    }
  }

  private require(threadId: string): OpenCodeThreadSession {
    const session = this.sessions.get(threadId);
    if (session === undefined) {
      throw new Error(`OpenCode has no live session for thread ${threadId}.`);
    }
    return session;
  }
}

/** One server of the pool: a project and the key it was acquired under. */
interface ServerRef {
  projectDir: string;
  poolKey: string;
}

/** A server's identity as one string, for the recycle bookkeeping. NUL cannot occur in a path. */
function serverIdOf(server: ServerRef): string {
  return `${server.projectDir}\u0000${server.poolKey}`;
}

/**
 * Agent Profiles: OpenCode reads no per-thread profile — a profile thread is isolated ONLY by
 * running on its prepared version's keyed server (`serverPool.key` =
 * {@link opencodeProfilePoolKey}, its env pointing the server at the version's config). A
 * profile start or fork without that key (the account's global server, another version's key)
 * would run with the GLOBAL setup, so it is refused — as is one whose manifest does not load.
 */
async function assertProfileServerPool(input: Pick<StartSessionInput, "profile" | "serverPool">): Promise<void> {
  if (input.profile === undefined) return;
  await loadProfileManifest(input, "opencode");
  const expected = opencodeProfilePoolKey(input.profile.profileId, input.profile.preparedDir);
  if (input.serverPool?.key !== expected) {
    throw new ProfileLaunchError(
      "This chat's Agent Profile was not handed its own OpenCode server, so the agent was not started (it would have run with the Global setup). Try again in a moment."
    );
  }
}

/**
 * The project directory a thread belongs to — half the pool's key, and the whole
 * basis of §3.2's "one `opencode serve` **per project**, shared by its
 * threads".
 *
 * It reads `projectPath` **structurally** rather than off `StartSessionInput`,
 * because the field is the host's to add: until it lands, a thread at
 * `/p/packages/ui` would otherwise key its own server and a project would run
 * as many `opencode serve` children, ports and ~4.3 MB catalogue probes as it
 * has threads. `cwd` is the fallback, which is exactly the old behaviour, so
 * this is correct before and after the seam exists.
 *
 * The path is resolved, never trusted verbatim: a directory that does not
 * exist is **not** rejected by the server — it silently serves a different
 * instance scope (fixtures README observation 21).
 *
 * The parameter is the two fields this reads rather than `StartSessionInput`,
 * so the **snapshot probe** — which carries a `cwd` and nothing else — keys the
 * pool through this same function. Two spellings of one project must not start
 * two servers, whichever surface asked.
 */
function projectDirFor(input: { cwd: string; projectPath?: string }): string {
  const candidate = (input as { projectPath?: unknown }).projectPath;
  if (typeof candidate === "string" && candidate.trim().length > 0) {
    return resolvePath(candidate);
  }
  return resolvePath(input.cwd);
}

export const createOpenCodeAdapter: AdapterFactory = async (
  context: AdapterContext
): Promise<AgentAdapter> => {
  // Acquiring an adapter happens before the command gate opens (§3.1), so the
  // factory may resolve a binary — but must not start a provider session, and
  // a missing binary must not fail the whole host.
  const adapter = new OpenCodeAdapterImpl(context);
  return await Promise.resolve(adapter);
};

/** §3.2 layer one — the pending seed the snapshot registry reads at construction. */
export { pendingSnapshot as pendingOpenCodeSnapshot } from "./snapshot.ts";
