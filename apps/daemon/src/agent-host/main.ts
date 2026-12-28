/**
 * Agent host — the process entry and composition root (spec §3.1, §3.3, §8).
 *
 * A separate long-lived Node process, run with tsx like the daemon, in a tmux
 * service session (`orqsvc-agent-host`) so `KillMode=process` cannot take it
 * down with a deploy. It hosts the four adapters, owns every provider child,
 * owns the per-thread event logs, and serves the unix-socket HTTP API the
 * daemon proxies.
 *
 * **Readiness is a gate, not a race** (§3.1, §8). The socket may be bound, but
 * `GET /health` is answered only once the store is open, the adapters are
 * acquired and the §3.3 reconcile has been scheduled. Every fallible startup
 * step sits before that boundary; a failure fails the gate, and every queued
 * and subsequent command answers with that error rather than hanging.
 *
 * **No lazy dynamic `import()`** anywhere under this directory (§8): a host
 * that survives a deploy runs old code until the drain-restart, and loading
 * changed source into it is a correctness bug.
 */

import { randomBytes, randomUUID } from "node:crypto";
import { readCodeStamp } from "./support/code-stamp.ts";
import { accessSync, constants as fsConstants, statSync } from "node:fs";
import { chmod, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { delimiter, dirname, isAbsolute, join, resolve as resolvePath, sep } from "node:path";

import {
  agentChatDir,
  agentChatIndexPath,
  agentChatThreadAttachmentsDir,
  agentChatThreadLeftoverWorkPath,
  agentHostSocketPath,
  agentHostTokenPath,
  appConfigPath,
  continueThreadsForProject,
  createDefaultAppConfig,
  agentChatThreadForkHandoffPath,
  agentAccountsFile,
  daemonConfigDir,
  daemonConfigPath,
  defaultSocketPath,
  expandVars,
  parseAgentAccounts,
  parseAppConfig,
  parseDaemonConfig,
  parseSessionsConfig,
  resolveDaemonPaths,
  resolveIdleCompaction,
  autoCompactLimitsFor,
  sessionsIndexPath,
  type IdleCompactionMode
} from "@orquester/config";
import { REGISTRY, type RegistryEntryDef } from "@orquester/registry";
import { SYSTEM_ACCOUNT_ID } from "@orquester/api";
import type { AccountHome, AgentAdapterId, ProviderSnapshot } from "@orquester/api/agent-chat";

import type { AdapterContext, AdapterFactory, AdapterLogger, AgentAdapter } from "./adapter.ts";
import {
  ADAPTER_IDS,
  ADAPTER_PENDING_SNAPSHOTS,
  SNAPSHOT_TIMEOUTS_MS,
  adapterFactory
} from "./adapters/index.ts";
import { createCheckpointService } from "./checkpoints/index.ts";
import type { AgentHostStopResponse } from "@orquester/api/agent-chat";
import { AGENT_HOST_ENV, newHostInstanceId, type RetireHostResponse } from "./host-protocol.ts";
import { createThreadOwnership, guardThreadWrites, parseForeignThreadsFile } from "./orchestration/ownership.ts";
import {
  createThreadIndex,
  createUnavailableThreadIndex,
  type ThreadIndex
} from "./index/index.ts";
import { createIngestion } from "./ingestion/index.ts";
import { createDaemonLaunchProfileClient } from "./orchestration/launch-profile.ts";
import { createFileLaunchConfigStore } from "./orchestration/launch-config.ts";
import { createFileForkHandoffStore } from "./orchestration/fork.ts";
import { createLivenessRegistry } from "./orchestration/liveness.ts";
import { createOrchestrator, type Orchestrator } from "./orchestration/orchestrator.ts";
import {
  createProviderSnapshotRegistry,
  type ManagedProviderSnapshotRegistry
} from "./orchestration/provider-snapshots.ts";
import { systemClock, systemIdGen } from "./orchestration/runtime-seams.ts";
import { createAgentHostServer, type AgentHostServer } from "./server/index.ts";
import { createThreadStore } from "./store/index.ts";
import { buildProviderEnv, providerNodePreload } from "./support/env.ts";
import { stopThreadProviderGroups } from "./support/leftover-processes.ts";
import {
  createDaemonForwarder,
  createDaemonManifestClient,
  createSessionToolsHost,
  type SessionToolsHost
} from "./session-tools/index.ts";
import { SessionSecretRedactor } from "./session-tools/secret-redaction.ts";
// boxes:
import { createAgentHostBoxes, type AgentHostBoxes, type BoxConnector } from "./boxes/index.ts";
import { createDaemonBoxSyncClient, createDaemonBoxTokenSource } from "./boxes/daemon-client.ts";
import { connectBoxRelay } from "../boxes/client/index.ts";

/**
 * How long a host teardown lets the consumers read what the adapters'
 * teardown queued, once every `stopAll()` resolved (`stop()` below). Reading
 * a closed stream to its end takes a few milliseconds per row; the bound only
 * matters for a stream that never ends. It is the one wait on the consumers:
 * `stop()` awaits them nowhere else, so a stream that never ends holds the
 * stop for this long and no longer.
 */
const TEARDOWN_CONSUME_MS = 1_000;

// ---------------------------------------------------------------------------
// Small host-local helpers
// ---------------------------------------------------------------------------

/** `--appdir <dir>` / `--appdir=<dir>`, the same spelling `cli.ts` accepts. */
function parseHostArgs(args: readonly string[]): { appdir?: string } {
  const eq = args.find((arg) => arg.startsWith("--appdir="));
  if (eq) {
    return { appdir: eq.slice("--appdir=".length) };
  }
  const index = args.indexOf("--appdir");
  const value = index !== -1 ? args[index + 1] : undefined;
  return value !== undefined ? { appdir: value } : {};
}

function isExecutable(path: string): boolean {
  try {
    if (!statSync(path).isFile()) return false;
    accessSync(path, fsConstants.X_OK);
    return true;
  } catch {
    return false;
  }
}

/**
 * Resolve a registry `bin` to an **absolute** executable against the session
 * PATH. Must be a real executable, not a shim or a bare name: the Claude SDK
 * spawns the path directly, without a shell and without PATH resolution (§10).
 */
function resolveBinOnPath(bin: string, path: string): string | null {
  if (isAbsolute(bin)) {
    return isExecutable(bin) ? bin : null;
  }
  const exts = process.platform === "win32" ? [".exe", ".cmd", ".bat", ""] : [""];
  for (const dir of path.split(delimiter).filter(Boolean)) {
    for (const ext of exts) {
      const candidate = join(dir, bin + ext);
      if (isExecutable(candidate)) return candidate;
    }
  }
  return null;
}

/**
 * The PATH a provider child runs with — deliberately wider than the daemon's
 * own, which under systemd omits the per-user bin dirs sessions get (§3.1).
 * Mirrors `sessionPath()` in `apps/daemon/src/tmux.ts`; duplicated rather than
 * imported so the host process never loads the daemon's module graph.
 */
export function hostSessionPath(env: NodeJS.ProcessEnv = process.env): string {
  const home = env.HOME ?? homedir();
  const extras = [
    join(home, ".local", "bin"),
    join(home, ".bun", "bin"),
    join(home, ".cargo", "bin"),
    join(home, ".deno", "bin"),
    join(home, "go", "bin")
  ];
  const inherited = (env.PATH ?? "").split(delimiter).filter(Boolean);
  const seen = new Set(inherited);
  return [...extras.filter((dir) => !seen.has(dir)), ...inherited].join(delimiter);
}

function consoleLogger(): AdapterLogger {
  const write = (level: string) => (message: string, detail?: unknown) => {
    const line = `[agent-host] ${level} ${message}`;
    if (detail === undefined) {
      console.error(line);
      return;
    }
    console.error(line, detail);
  };
  return {
    debug: process.env.ORQUESTER_AGENT_HOST_DEBUG === "1" ? write("debug") : () => undefined,
    info: write("info"),
    warn: write("warn"),
    error: write("error")
  };
}

/**
 * The registry `refId → adapter` map, from the catalog's `chat` block (§5.3).
 *
 * Deliberately WITHOUT the row's `args`: those are the terminal launcher's
 * flags (`--dangerously-skip-permissions`, `--effort …`, `--yolo`) and a chat
 * launch never sees them. Permissions come only from the thread's
 * `runtimeMode`, effort only from its model selection.
 */
function buildRefIdIndex(): Map<string, { adapter: AgentAdapterId; bins: string[] }> {
  const index = new Map<string, { adapter: AgentAdapterId; bins: string[] }>();
  for (const entry of REGISTRY.agents as readonly RegistryEntryDef[]) {
    if (!entry.chat) continue;
    index.set(entry.id, { adapter: entry.chat.adapter, bins: [...entry.bin] });
  }
  return index;
}

/**
 * The managed-account family for an adapter. OpenCode has no managed account
 * family, so an `account` home there falls back to the daemon user's HOME.
 */
function accountFamilyFor(adapter: AgentAdapterId): "claude" | "codex" | "grok" | null {
  return adapter === "claude" || adapter === "codex" || adapter === "grok" ? adapter : null;
}

/**
 * Host updates (spec 2026-11-01 P2.3 R15): what the daemon told this host instance to be — its
 * generation, socket, token file and the threads other live hosts own. Without the variables it
 * is generation 0 on the legacy names with no foreign threads, as every host before generations.
 * A malformed generation, or a foreign-threads file that is named but cannot be read or parsed,
 * fails the boot: a host must never guess which threads are another's.
 */
export async function readHostBootInputs(
  env: NodeJS.ProcessEnv,
  appdir: string
): Promise<{ generation: number; socketPath: string; tokenPath: string; foreignThreadIds: string[] }> {
  const rawGeneration = env[AGENT_HOST_ENV.generation];
  const generation = rawGeneration === undefined || rawGeneration === "" ? 0 : Number(rawGeneration);
  if (!Number.isSafeInteger(generation) || generation < 0) {
    throw new Error(`${AGENT_HOST_ENV.generation} must be a non-negative integer, not '${rawGeneration}'.`);
  }
  const platform = process.platform === "win32" ? "win32" : "linux";
  const socketPath = env[AGENT_HOST_ENV.socket] || agentHostSocketPath(appdir, platform, generation);
  const tokenPath = env[AGENT_HOST_ENV.tokenPath] || agentHostTokenPath(appdir, generation);
  const foreignPath = env[AGENT_HOST_ENV.foreignThreads];
  let foreignThreadIds: string[] = [];
  if (foreignPath !== undefined && foreignPath !== "") {
    try {
      foreignThreadIds = parseForeignThreadsFile(await readFile(foreignPath, "utf8"));
    } catch (error) {
      throw new Error(
        `The foreign-threads file ${AGENT_HOST_ENV.foreignThreads} names could not be read: ${error instanceof Error ? error.message : String(error)}`
      );
    }
  }
  return { generation, socketPath, tokenPath, foreignThreadIds };
}

async function readOrCreateToken(path: string): Promise<string> {
  try {
    const existing = (await readFile(path, "utf8")).trim();
    if (existing.length > 0) {
      return existing;
    }
  } catch {
    // Not written yet: the host is being started outside the daemon's normal
    // spawn path.
  }
  const token = randomBytes(32).toString("base64url");
  await mkdir(dirname(path), { recursive: true }).catch(() => undefined);
  await writeFile(path, `${token}\n`, { encoding: "utf8", mode: 0o600 });
  await chmod(path, 0o600).catch(() => undefined);
  return token;
}

// ---------------------------------------------------------------------------
// The host
// ---------------------------------------------------------------------------

export interface AgentHost {
  readonly hostInstanceId: string;
  readonly orchestrator: Orchestrator;
  readonly server: AgentHostServer;
  /** Resolves when the command gate is open (or rejects with the startup error). */
  readonly ready: Promise<void>;
  stop(): Promise<void>;
}

interface StartAgentHostOptions {
  appdir?: string;
  env?: NodeJS.ProcessEnv;
  logger?: AdapterLogger;
  /**
   * Called once an intentional `POST /stop` has fully torn the host down —
   * every provider child stopped, every `session.exited` written. The daemon
   * waits for this PROCESS to exit (its tmux service session ends with it)
   * before spawning the replacement, so the process entry passes
   * `process.exit` here rather than trusting an event loop that may still
   * hold a handle to wind down on its own.
   */
  onStopped?: () => void;
  /**
   * boxes (spec 2026-10-19 §8.5): opens a box's local relay socket — `connectBoxRelay` from
   * `../boxes/client/` in production. Absent: a box thread's start fails with a message saying
   * this host cannot reach boxes (never runs its CLI here instead).
   */
  boxConnector?: BoxConnector;
  /**
   * The factory of each adapter id named here instead of the registry's (`adapters/index.ts`):
   * a stand-in provider for a host booted by a test fixture. Absent in production.
   */
  adapterFactories?: Partial<Record<AgentAdapterId, AdapterFactory>>;
  /** Absent: `TEARDOWN_CONSUME_MS`. A test raises it, so a busy machine cannot cut the last rows. */
  teardownConsumeMs?: number;
}

export async function startAgentHost(
  options: StartAgentHostOptions = {}
): Promise<AgentHost> {
  const env = options.env ?? process.env;
  const logger = options.logger ?? consoleLogger();
  const homeDir = env.HOME ?? homedir();
  const appdir = resolvePath(options.appdir ?? env.ORQUESTER_APPDIR ?? join(homeDir, ".orquester"));
  const startedAt = new Date().toISOString();
  const hostInstanceId = newHostInstanceId();

  const clock = systemClock;
  const ids = systemIdGen;
  const stateDir = agentChatDir(appdir);
  const tmpDir = env.TMPDIR ?? join(appdir, "tmp");
  const sessionPath = hostSessionPath(env);
  const refIds = buildRefIdIndex();

  await mkdir(stateDir, { recursive: true });
  await mkdir(tmpDir, { recursive: true });

  // Host updates (P2.3 R15): first, before anything is bound or read — a bad input fails the boot.
  const boot = await readHostBootInputs(env, appdir);
  const token = await readOrCreateToken(boot.tokenPath);
  const socketPath = boot.socketPath;
  // Which threads this host owns (P2.3 R16–R21): every guard below reads it.
  const ownership = createThreadOwnership({ foreignThreadIds: boot.foreignThreadIds });

  // ---- session tools (design 2026-10-14 §1; unified MCP design 2026-10-15 §9.4) --
  // The static chat catalog, advertised per thread: each provider session's list, instruction
  // block and MCP denials come from the DAEMON's manifest (the frozen legacy definitions from a
  // daemon that predates it). Calls and manifests go to the daemon's socket — the path the daemon
  // passed (`ORQUESTER_DAEMON_SOCK`), else the appdir's default — with this host's own token.
  const daemonSocketPath =
    env.ORQUESTER_DAEMON_SOCK ??
    defaultSocketPath(appdir, process.platform === "win32" ? "win32" : "linux");
  // Secrets a session tool hands a thread (`request_secret`) are masked in
  // everything of that thread the host persists (design 2026-10-14 §5).
  const secretRedactor = new SessionSecretRedactor();
  const sessionTools: SessionToolsHost = createSessionToolsHost({
    forward: createDaemonForwarder({ socketPath: () => daemonSocketPath, token }),
    manifest: createDaemonManifestClient({ socketPath: () => daemonSocketPath, token }),
    logger,
    // A degraded denial (§12.1) is a row on the thread, never silent.
    onWarning: (threadId, message) => orchestrator?.noteSessionToolsWarning(threadId, message),
    onSecretValues: (threadId, values) => secretRedactor.remember(threadId, values)
  });

  // ---- boxes (spec 2026-10-19 §7, §8.4, §8.5) ----------------------------
  // Agent CLIs of box projects run in their box: the relay connector, the token broker and the
  // sync seams (both on the daemon's socket, with this host's bearer).
  const boxes: AgentHostBoxes = createAgentHostBoxes({
    appdir,
    connector: options.boxConnector ?? null,
    tokens: createDaemonBoxTokenSource({ socketPath: () => daemonSocketPath, token }),
    sync: createDaemonBoxSyncClient({ socketPath: () => daemonSocketPath, token }),
    logger
  });

  // ---- services ----------------------------------------------------------
  const liveness = createLivenessRegistry();
  const launchConfigs = createFileLaunchConfigStore({ rootDir: stateDir });
  const forkHandoffs = createFileForkHandoffStore((threadId) =>
    agentChatThreadForkHandoffPath(appdir, threadId)
  );
  // Exactly ONE checkpoint service for the host: its git permit pool is per
  // instance, so a second one would double the concurrency §5.4 bounds.
  const checkpoints = createCheckpointService({
    clock,
    gitEnv: {
      PATH: sessionPath,
      HOME: homeDir,
      TMPDIR: tmpDir,
      GIT_TERMINAL_PROMPT: "0"
    },
    // boxes: a box project's git runs in its box (refs in the box's repository).
    runnerFor: async (cwd) => {
      const box = orchestrator?.launchConfigForCwd(cwd)?.box;
      return box !== undefined ? boxes.gitRunner(box) : null;
    },
    log: (message, detail) => logger.debug(message, detail)
  });

  // `rootDir` is `<appdir>/daemon/agent`, NOT the appdir. The delete hook runs
  // before the directory is removed and a throw there aborts the delete, so a
  // thread can never be deleted and leave its checkpoint refs behind (§5.4).
  //
  // Host updates (P2.5 I1): wrapped so no write of another host's thread reaches its files, from
  // the orchestrator, a route or an adapter; and its sweeps never touch such a thread, nor run at
  // all while this host retires (P2.3 R16, R18).
  const store = guardThreadWrites(
    createThreadStore({
      rootDir: stateDir,
      clock,
      idGen: ids,
      homeDirs: [homeDir],
      deleteThreadRefs: (input) => checkpoints.deleteThreadRefs(input),
      logger: { warn: (message, detail) => logger.warn(message, detail) },
      sweepScope: { owns: (threadId) => !ownership.isForeign(threadId), suspended: () => ownership.retiring },
      sharedReceipts: () => ownership.shared()
    }),
    ownership
  );

  /**
   * OpenCode's shared per-project server is built with a synthetic
   * `project:<dir>` session id, because it belongs to no single thread (§3.2).
   * Resolve the project's launcher env for it; anything else, or an unknown
   * project, degrades to no launcher env.
   */
  const PROJECT_PSEUDO_THREAD_PREFIX = "project:";
  const projectLaunchConfig = (threadId: string) =>
    threadId.startsWith(PROJECT_PSEUDO_THREAD_PREFIX)
      ? (orchestrator?.launchConfigForCwd(
          threadId.slice(PROJECT_PSEUDO_THREAD_PREFIX.length)
        ) ?? null)
      : null;

  /**
   * Exact secrets this host injects into children, masked wherever they could
   * surface (a CLI echoing its resolved config on stderr, an error message).
   * A launcher-env token can be a bare hex string that matches no credential
   * shape, so nothing but the literal catches it.
   */
  const hostInjectedSecrets: string[] = [];
  const noteInjectedSecret = (value: string | undefined): void => {
    if (value !== undefined && value.length >= 8 && !hostInjectedSecrets.includes(value)) {
      hostInjectedSecrets.push(value);
    }
  };

  /**
   * §4.6.4's optional refresh `cwd` becomes a spawn cwd and a
   * `<cwd>/.claude/skills` readdir, so it is confined to the workspaces root
   * the way every other path-taking route on this daemon is.
   */
  const workspacesRoot = await resolveWorkspacesRoot(appdir, homeDir, env);
  const isAllowedCwd = (candidate: string): boolean => {
    if (workspacesRoot === null) {
      // The daemon's config could not be read, so there is no root to confine
      // to; refusing every per-cwd refresh would be worse than today.
      return true;
    }
    const resolved = resolvePath(candidate);
    return resolved === workspacesRoot || resolved.startsWith(`${workspacesRoot}${sep}`);
  };

  const shutdown = new AbortController();

  // ---- adapters (acquired BEFORE the gate opens, §3.1) -------------------
  const adapters = new Map<AgentAdapterId, AgentAdapter>();

  const autoCompactLimits = autoCompactLimitsReader(appdir, logger);

  const adapterContext = (adapter: AgentAdapterId): AdapterContext => ({
    logger,
    clock,
    ids,
    resolveAttachmentPath: (threadId, attachmentId) =>
      store.resolveAttachment(threadId, attachmentId),
    attachmentsDir: (threadId) => agentChatThreadAttachmentsDir(appdir, threadId),
    // An adapter's own bytes (an MCP App's snapshot, spec 2026-10-14 §3),
    // claimed exactly as an upload is: staged where the store's `.part` sweep
    // reaches, copied in by `putAttachment` (which checks the bounds), staged
    // copy removed whatever happens.
    storeAttachment: async (threadId, input) => {
      const stagingDir = store.pendingAttachmentsDir();
      await mkdir(stagingDir, { recursive: true });
      const staged = join(stagingDir, `adapter-${randomUUID()}.part`);
      try {
        // An MCP App's snapshot: a remembered secret is masked here too (§5).
        // A generated image's bytes are binary, written as they decode.
        if (input.encoding === "base64") {
          await writeFile(staged, Buffer.from(input.bytes, "base64"), { mode: 0o600 });
        } else {
          await writeFile(staged, secretRedactor.maskText(threadId, input.bytes), { encoding: "utf8", mode: 0o600 });
        }
        const ref = await store.putAttachment({
          threadId,
          name: input.name,
          mimeType: input.mimeType,
          sourcePath: staged
        });
        return ref.id;
      } finally {
        await rm(staged, { force: true }).catch(() => undefined);
      }
    },
    leftoverWorkPath: (threadId) => agentChatThreadLeftoverWorkPath(appdir, threadId),
    idleCompactionMode: (home) => idleCompactionModeFor(appdir, home),
    autoCompactLimits: () => autoCompactLimits(adapter),
    logRawFrame: (threadId, frame) => store.logRawFrame(threadId, secretRedactor.redactFrame(threadId, frame)),
    buildEnv: ({ threadId, home, projectPath, extraEnv }) => {
      // The §6.1 launcher env the daemon composed for this thread: the registry
      // entry's own env (which already carries `<appdir>/daemon/env/<id>.env`)
      // under every `resolveExtraEnv` contributor. It layers OVER the adapter's
      // own extras, exactly as the terminal wrapper's `export` wins over
      // `tmux -e`.
      // A child shared by a project (OpenCode's server, §3.2) names the project
      // rather than a thread, so it resolves the project's launcher env.
      const launch =
        orchestrator?.launchConfig(threadId) ??
        (projectPath !== undefined
          ? (orchestrator?.launchConfigForCwd(projectPath) ?? null)
          : null) ??
        projectLaunchConfig(threadId);
      const accountHomeDir = launch?.homePath ?? (home.kind !== "system" ? home.path : undefined);
      const env = buildProviderEnv({
        adapter,
        sessionPath,
        tmpDir,
        homeDir,
        ...(accountHomeDir !== undefined ? { accountHomeDir } : {}),
        extraEnv: { ...extraEnv, ...launch?.launchEnv },
        sessionId: threadId,
        // One marker per launch — every call builds one child's env — and
        // never the injectable `uuid()`, whose deterministic test ids two
        // hosts could share. Every adapter's provider and what it starts carry
        // it, so Settings → System can reach what outlives the provider; the
        // adapters sweep by it at a session's end (Grok stamps its own value over
        // this one; the others: `support/provider-leftovers.ts`).
        launchId: randomUUID(),
        // Checked per spawn: the plugin can be turned on while the host runs.
        nodePreloadPath: providerNodePreload(appdir)
      });
      // The `unset` half of §3.1: the daemon names the ambient vars this launch
      // must not carry, and they are removed after everything else is layered.
      for (const name of launch?.unsetEnv ?? []) {
        delete env[name];
      }
      // Remember what we handed out so the redactor can mask it by value.
      for (const [key, value] of Object.entries(env)) {
        if (/(_API_KEY|_TOKEN)$/.test(key)) {
          noteInjectedSecret(value);
        }
      }
      return env;
    },
    resolveBin: async (refId: string) => {
      const entry = refIds.get(refId);
      if (!entry) return null;
      for (const bin of entry.bins) {
        const resolved = resolveBinOnPath(bin, sessionPath);
        if (resolved) return resolved;
      }
      return null;
    },
    sessionPath: () => sessionPath,
    tmpDir: () => tmpDir,
    signal: shutdown.signal,
    sessionTools,
    // boxes:
    boxes
  });

  // ---- provider snapshots ------------------------------------------------
  /**
   * The CLI a provider's cached snapshot was probed against (§3.2 layer two).
   * Resolved against the SESSION path, exactly as a launch resolves it, so a
   * cache written before an `npm install -g` moved the binary is discarded
   * rather than rendered. A plain PATH walk — cheap enough to run at boot and
   * on every store.
   */
  const probeBinPath = (id: AgentAdapterId): string | null => {
    for (const entry of refIds.values()) {
      if (entry.adapter !== id) continue;
      for (const bin of entry.bins) {
        const resolved = resolveBinOnPath(bin, sessionPath);
        if (resolved) return resolved;
      }
    }
    return null;
  };

  const snapshots: ManagedProviderSnapshotRegistry = createProviderSnapshotRegistry({
    probes: ADAPTER_IDS.map((id) => ({
      id,
      // E9: an adapter whose catalogue lives behind a server it must start
      // first needs a window covering the start too. Data, per adapter — every
      // other probe keeps the tight auth window.
      ...(SNAPSHOT_TIMEOUTS_MS[id] !== undefined ? { timeoutMs: SNAPSHOT_TIMEOUTS_MS[id] } : {}),
      // §3.2 layer one: the synchronous seed the registry holds from
      // construction, so `GET /providers` is never `[]`. Read from the module
      // rather than from `adapters.get(id)` — no adapter exists yet here.
      pending: ADAPTER_PENDING_SNAPSHOTS[id],
      // §3.2 layer two: what the on-disk cache is correlated against.
      identity: () => ({ binPath: probeBinPath(id) }),
      refresh: async (input?: { cwd?: string; background?: ProviderSnapshot }): Promise<ProviderSnapshot> => {
        const adapter = adapters.get(id);
        if (!adapter) {
          throw new Error(`Adapter '${id}' is not available.`);
        }
        // Codex's catalogue exists only behind a signed-in `model/list`; the other adapters keep
        // their bundled or host-level catalogues.
        const home = id === "codex" ? await defaultProbeHome(appdir, id) : null;
        return adapter.refreshSnapshot({ ...input, ...(home !== null ? { home } : {}) });
      }
    })),
    stateDir,
    logger,
    clock
  });

  // ---- thread index (design 2026-09-23, C) --------------------------------
  // A disposable cache of turn boundaries and full text, derived from the
  // logs. The orchestrator is built with a stand-in the real file is plugged
  // into only AFTER the gate (`openThreadIndex`): opening it runs SQLite's
  // `quick_check` over every page, and that cost grows with the history it
  // indexes — nothing new may block readiness (invariant 2).
  const threadIndex = deferredThreadIndex();

  // ---- orchestration -----------------------------------------------------
  // The ingestion sink is late-bound: ingestion needs somewhere to deliver
  // translated events, and that somewhere is the orchestrator's own append
  // path, which needs ingestion to exist first.
  let orchestrator: Orchestrator | null = null;
  const ingestion = createIngestion({
    sink: async (threadId, events) => {
      if (!orchestrator) return;
      await orchestrator.ingestionSink(threadId, events);
    },
    liveness,
    clock,
    idGen: ids,
    // Without these three the behaviour is silently off: no seeded session
    // state after a restart, a provider retitle overwriting a manual rename,
    // no §5.4 placeholder, and nothing routing `account.rate-limits.updated`
    // onto the provider snapshot.
    threadContext: (threadId) => orchestrator?.threadContext(threadId) ?? null,
    placeholderCheckpoint: (input) =>
      orchestrator?.placeholderCheckpoint({
        threadId: input.threadId,
        turnId: input.turnId
      }) ?? null,
    onAccountEvent: (event) => orchestrator?.onAccountEvent(event),
    logger: { warn: (message, detail) => logger.warn(message, detail) },
    // The provenance of a session-tool row (design 2026-10-14 §1.5).
    sessionToolNames: sessionTools.knownNames,
    secrets: secretRedactor
  });

  // The server is created after the orchestrator; a release ends the thread's streams there.
  let endThreadStreams = (_threadId: string): void => undefined;
  orchestrator = createOrchestrator({
    store,
    ownership,
    onThreadReleased: (threadId) => endThreadStreams(threadId),
    stopForeignProviderProcesses: async (threadId) => {
      const swept = await stopThreadProviderGroups(threadId);
      if (swept.found > 0) {
        logger.warn("agent-host: stopped provider processes another host left for a thread it adopts", { threadId, ...swept });
      }
    },
    ingestion,
    checkpoints,
    liveness,
    snapshots,
    adapters,
    logger,
    hostInstanceId,
    adapterForRefId: (refId) => refIds.get(refId)?.adapter ?? null,
    resolveHome: async ({ adapter, accountId, home, threadId }): Promise<AccountHome> => {
      // The daemon resolved the absolute home when it created the thread and
      // it is the authority: it read the same `ACCOUNT_HOME_ENV_VAR` the child
      // itself will read. The conventions below are the fallback for a thread
      // created before the daemon sent one.
      const launch = orchestrator?.launchConfig(threadId) ?? null;
      const family = accountFamilyFor(adapter);
      if (home === "account" && (launch?.homePath || (family && accountId.length > 0))) {
        return {
          kind: "account",
          accountId,
          path:
            launch?.homePath ??
            join(daemonConfigDir(appdir), "agent-accounts", family!, accountId, "home")
        };
      }
      return { kind: "system", path: launch?.homePath ?? homeDir };
    },
    continuationEnabled: (projectPath) => continuationEnabledFor(appdir, projectPath, env),
    isThreadClosed: (threadId) => isThreadClosedFor(appdir, threadId),
    launchConfigs,
    forkHandoffs,
    clock,
    ids,
    index: threadIndex,
    // An interrupted turn ends the session-tool calls it was waiting on.
    onTurnInterrupt: (threadId: string) => sessionTools.abortThreadCalls(threadId),
    // A pushed manifest the live session could not take in-session (unified MCP §9.3): restart it
    // with resume at its next idle point.
    sessionToolsStale: (threadId: string) => sessionTools.needsRestart(threadId),
    autoCompactLimits,
    // boxes: a box thread's turn end mirrors its transcript back, closes its config-change set and
    // renews a login file that runs short.
    onTurnEnded: ({ threadId, adapter, cwd, launch, resumeCursor }) => {
      if (launch?.box === undefined) return;
      boxes.turnEnded({
        threadId,
        adapter,
        cwd,
        box: launch.box,
        ...(launch.profile !== undefined ? { profile: launch.profile } : {}),
        ...(launch.launchEnv !== undefined ? { launchEnv: launch.launchEnv } : {}),
        ...(launch.homePath !== undefined ? { homePath: launch.homePath } : {}),
        resumeCursor
      });
    },
    // boxes: a box thread's turn start marks the turn, so its box config changes group per turn.
    onTurnStarted: ({ threadId, launch }) => {
      if (launch?.box === undefined) return;
      boxes.turnStarted({ threadId, box: launch.box });
    },
    onThreadDeleted: (threadId: string) => sessionTools.forgetThread(threadId),
    // Agent Profiles: the daemon's current launch for a profile thread, before each session start.
    launchProfile: createDaemonLaunchProfileClient({ socketPath: () => daemonSocketPath, token }),
    // A fork's child masked with its parent's secrets; an MCP App's answers masked (§5).
    secrets: {
      link: (threadId, parentThreadId) => secretRedactor.link(threadId, parentThreadId),
      maskValue: (threadId, value) => secretRedactor.maskValue(threadId, value)
    }
  });
  const host = orchestrator;

  // ---- server ------------------------------------------------------------
  let stopping = false;
  let intentionalStopMarkers: string[] = [];
  const server = createAgentHostServer({
    orchestrator: host,
    store,
    // Unified MCP §9.3: the daemon's new manifest for a thread.
    sessionToolsRefresh: async (threadId, body) => ({ applied: await sessionTools.applyManifest(threadId, body.manifest) }),
    logger,
    hostInstanceId,
    token,
    socketPath,
    tmpDir,
    startedAt,
    generation: boot.generation,
    // Host updates (P2.3 R18): the owned set kept and the rest released first — their last rows
    // still reach the index — then the shared caches this host stops writing: the thread index
    // (flushed and closed) and the provider-snapshot file. Store sweeps stop by themselves
    // (`sweepScope`). Repeatable.
    onRetire: async (): Promise<RetireHostResponse> => {
      const ownedThreadIds = await host.retire();
      snapshots.suspendPersistence();
      await snapshots.flush();
      await threadIndex.suspend().catch((error: unknown) => {
        logger.warn("agent-host: the thread index did not close cleanly for the retirement", error);
      });
      return { ownedThreadIds };
    },
    // P2.3 R21: the caches back — the index reopened and caught up over every thread this host
    // owns (it wrote them while the file was closed), the snapshot file written again.
    onUnretire: async (): Promise<RetireHostResponse> => {
      const ownedThreadIds = await host.unretire();
      snapshots.resumePersistence();
      openThreadIndex();
      return { ownedThreadIds };
    },
    // Read ONCE at boot: this is the code this process is running, which is
    // the whole point — after a deploy the checkout moves and this does not.
    codeStamp: readCodeStamp(),
    // Everything that leaves the host as a message goes through the same
    // redaction the stderr path uses (§3.1).
    homeDirs: [homeDir],
    secretLiterals: hostInjectedSecrets,
    isAllowedCwd,
    onStop: async (): Promise<AgentHostStopResponse> => {
      // The intentional stop of §3.3: write every continuation marker for a
      // running thread with a usable cursor — where its project opted in — and,
      // goals §5.5, the goal resume mark (`resumeGoalAfterRestart`) for every
      // thread whose goal is continuing on a live session with a usable cursor,
      // no opt-in needed, so the next host resumes its session after the gate —
      // all before acknowledging the request. Marking also tells the host it is
      // going away: a goal resume still owed from the previous boot keeps its
      // mark rather than start a provider child now.
      // Teardown starts from `afterStopResponse` below; scheduling it here as
      // a microtask raced the route's own `sendJson()` and produced the socket
      // hang-up that forced the 2026-09-23 deploy handover.
      const markedThreadIds = await host.markThreadsForContinuation();
      intentionalStopMarkers = markedThreadIds;
      return { ok: true, markedThreadIds };
    },
    afterStopResponse: () => {
      void stop().then(
        () => {
          options.onStopped?.();
        },
        async (error: unknown) => {
          logger.error("agent-host: intentional stop failed", error);
          // A cancelled restart must not inject a phantom continuation on the
          // next boot.
          await host.clearContinuationMarkers(intentionalStopMarkers).catch(() => undefined);
        }
      );
    },
    addProviderWatcher: () => snapshots.addWatcher()
  });

  endThreadStreams = (threadId) => server.endThreadStreams(threadId);

  // The socket is bound first so the daemon's connect succeeds; the health
  // request itself waits on the gate (§8: a bound socket is not readiness).
  await server.listen();

  const consumers: Array<Promise<void>> = [];

  /**
   * Open the index file and start its catch-up — after the gate, never on the
   * readiness path. A missing native driver or an unopenable file leaves the
   * index unavailable (history 503, search `indexed: false`); it can never
   * keep the host from serving.
   */
  const openThreadIndex = (): void => {
    if (stopping || ownership.retiring) return;
    try {
      threadIndex.open(
        createThreadIndex({ filePath: agentChatIndexPath(appdir), logger, clock })
      );
    } catch (error) {
      logger.warn("agent-host: the thread index is unavailable", error);
      // Settled as unavailable: left unopened, it would answer "catching up"
      // for the life of the host.
      threadIndex.open(createUnavailableThreadIndex());
      return;
    }
    void catchUpThreadIndex(threadIndex).catch((error: unknown) => {
      logger.warn("agent-host: the thread index catch-up failed", error);
    });
  };

  /**
   * Bring the index up to every log on disk, one thread at a time, AFTER the
   * gate and never awaited by it (invariant 2): the index is written strictly
   * after the log, so after a crash or a first boot it is behind, and each
   * thread's catch-up reads only the tail past the index's own cursor. A
   * thread that fails is logged and skipped — it is caught up by the next
   * boot. A stop waits for at most one step of it: `ThreadIndex.stop()` ends
   * the thread in flight at its next check (after its current read, or at its
   * next chunk boundary), its cursor left behind the log for the next boot,
   * and this loop ends at its next thread.
   */
  const catchUpThreadIndex = async (index: ThreadIndex): Promise<void> => {
    if (!index.available) return;
    // Begun before the first await, so no read can find the file open and the
    // walk not started: until a thread's own catch-up has run, a thread the
    // index is behind on reads `catching-up` (the prompt list answers
    // `catchingUp`), not as complete or as left behind.
    const sweep = index.beginCatchUpSweep();
    try {
      let threadIds: string[];
      try {
        threadIds = await store.listThreads();
      } catch (error) {
        logger.warn("agent-host: the thread index catch-up could not list threads", error);
        return;
      }
      for (const threadId of threadIds) {
        if (stopping) return;
        // Host updates (P2.3 R16): another host's thread is caught up when it is adopted.
        if (ownership.isForeign(threadId)) continue;
        try {
          const head = await store.loadHead(threadId);
          if (head === null) continue;
          await index.catchUp({
            threadId,
            projectPath: head.projectPath,
            title: head.title,
            logSeq: await store.lastSeq(threadId),
            read: (cursor) => store.readEventsFrom(threadId, cursor)
          });
        } catch (error) {
          if (stopping) return;
          logger.warn(`agent-host: the thread index catch-up failed for ${threadId}`, error);
        }
      }
    } finally {
      sweep.end();
    }
  };

  const stop = async (): Promise<void> => {
    if (stopping) return;
    stopping = true;
    // Before any adapter stops: background work the teardown ends from here
    // on is named in the chat (`orchestrator.beginTeardown`).
    host.beginTeardown();
    shutdown.abort();
    snapshots.stop();
    await server.close().catch((error: unknown) => {
      logger.warn("agent-host: server close failed", error);
    });
    for (const adapter of adapters.values()) {
      await adapter.stopAll().catch((error: unknown) => {
        logger.warn(`agent-host: ${adapter.id} stopAll failed`, error);
      });
    }
    // Every provider session is gone: no credential is left to honour.
    await sessionTools.stop().catch((error: unknown) => {
      logger.warn("agent-host: session tools did not stop cleanly", error);
    });
    // Every adapter ends its event stream once its sessions are stopped, and
    // a stop writes its last rows at its very end — Codex's whole teardown
    // (the turn's settle, each live task's `stopped`, the `session.exited`)
    // lands when its child exits. The orchestrator's stop below ends
    // consumption at once, so a row still queued then never reached the log:
    // each consumer reads its stream to the end first. Bounded — a stream
    // that never ends must not hold the stop.
    let consumed: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([
      Promise.allSettled(consumers),
      new Promise<void>((resolve) => {
        consumed = setTimeout(resolve, options.teardownConsumeMs ?? TEARDOWN_CONSUME_MS);
      })
    ]);
    clearTimeout(consumed);
    await host.stop().catch((error: unknown) => {
      logger.warn("agent-host: orchestrator stop failed", error);
    });
    // After the orchestrator, whose last commits still feed it: `stop`
    // applies every observe already queued, ends a catch-up in flight at its
    // next check — after its current read, or at its next chunk boundary,
    // its cursor left behind the log for the next boot's catch-up — and then
    // closes the file. So one big thread's catch-up cannot hold a deploy's
    // stop past the supervisor's exit bound.
    try {
      await threadIndex.stop();
    } catch (error) {
      logger.warn("agent-host: the thread index did not stop cleanly", error);
    }
    // Last: the store's sweep timer and its open raw-log handles. The timer is
    // `unref`'d, so this is about a deterministic stop rather than about the
    // process exiting — a sweep must not start while the log writers close.
    store.close();
    // The provider cache's last write, queued before `snapshots.stop()`, lands
    // before the stop resolves; the stopped registry queues none after it.
    await snapshots.flush();
    // The consumers are not awaited again: each ended within the bounded read
    // above — every adapter ends its stream after its teardown — or its stream
    // never ends, and then the orchestrator's stop drops whatever it would
    // still deliver. Waiting on it here held `stop()` for good (final review
    // A r1, m3).
  };

  const ready = (async (): Promise<void> => {
    await snapshots.load();
    for (const id of ADAPTER_IDS) {
      try {
        const adapter = await (options.adapterFactories?.[id] ?? adapterFactory(id))(adapterContext(id));
        adapters.set(id, adapter);
        // One consumer per adapter: the host's ingestion is the only reader of
        // an adapter's canonical event stream (§4.1).
        consumers.push(host.consume(adapter));
      } catch (error) {
        // An adapter that cannot be acquired must not keep the host from
        // serving the other three.
        logger.warn(`agent-host: adapter '${id}' is unavailable`, error);
      }
    }
    // §3.3 runs before the gate opens, and never blocks or fails startup.
    await host.reconcile();
    // Boot cleanup must never fold conversation histories. Production threads
    // can hold 40-100 MB event logs; the former deep sweep reread every one
    // after opening the gate, blocked the event loop, and made health + /stop
    // time out until the supervisor killed the new host. The cheap pass still
    // collects partial uploads and rotated raw logs. The store's six-hour
    // schedule owns the full attachment-reference sweep.
    void store.sweepStartup().catch((error: unknown) => {
      // Housekeeping that cannot run costs disk, not correctness.
      logger.warn("agent-host: the boot sweep failed", error);
    });
    host.openGate();
    // Probe providers without a correlated cache after readiness, without
    // awaiting them: a slow CLI must not delay the command gate.
    snapshots.startBootRefresh();
    // C: the index file opens on the NEXT turn of the loop, so the health
    // answer the gate just released goes out first; then the catch-up, never
    // awaited by anything.
    setImmediate(openThreadIndex);
    logger.info(`agent-host ready on ${socketPath}`, {
      hostInstanceId,
      adapters: [...adapters.keys()]
    });
  })();

  ready.catch((error: unknown) => {
    logger.error("agent-host: startup failed", error);
    host.failGate(error);
  });

  return {
    hostInstanceId,
    orchestrator: host,
    server,
    ready,
    stop
  };
}

/**
 * The index handle the orchestrator is built with (design 2026-09-23, C):
 * unavailable until the real index is `open`ed into it after the gate, then a
 * pass-through. Before that an `observe` is dropped — the boot catch-up reads
 * whatever it missed from the log, the index's only authority — while a
 * `deleteThread` is remembered and replayed, because no catch-up ever visits a
 * thread whose directory is gone.
 */
function deferredThreadIndex(): ThreadIndex & { open(index: ThreadIndex): void; suspend(): Promise<void> } {
  let target: ThreadIndex = createUnavailableThreadIndex();
  let opened = false;
  let closed = false;
  /** Host updates (P2.3 R18): closed for a retirement; an unretire opens it again. */
  let suspended = false;
  const deletedBeforeOpen = new Set<string>();
  return {
    get available() {
      return target.available;
    },
    open(index: ThreadIndex): void {
      if (opened || closed) {
        index.close();
        return;
      }
      opened = true;
      suspended = false;
      target = index;
      for (const threadId of deletedBeforeOpen) {
        index.deleteThread(threadId);
      }
      deletedBeforeOpen.clear();
    },
    observe: (input) => target.observe(input),
    drain: () => target.drain(),
    catchUp: (input) => target.catchUp(input),
    /**
     * Host updates (P2.3 R18): a retiring host stops writing the shared file — what is queued is
     * applied, then it closes — and the handle answers as one not open yet ("unavailable"
     * coverage) until an `open` after an unretire. A delete meanwhile is replayed then.
     */
    suspend: async (): Promise<void> => {
      if (closed) return;
      suspended = true;
      if (!opened) return;
      const previous = target;
      opened = false;
      target = createUnavailableThreadIndex();
      await previous.stop();
    },
    deleteThread: (threadId) => {
      if (!opened) {
        deletedBeforeOpen.add(threadId);
        return;
      }
      target.deleteThread(threadId);
    },
    cursor: (threadId) => target.cursor(threadId),
    turnByOrdinal: (threadId, ordinal) => target.turnByOrdinal(threadId, ordinal),
    turnById: (threadId, turnId) => target.turnById(threadId, turnId),
    totalTurns: (threadId) => target.totalTurns(threadId),
    turnsBefore: (threadId, input) => target.turnsBefore(threadId, input),
    rewindable: (threadId, turn) => target.rewindable(threadId, turn),
    itemPosition: (threadId, itemId) => target.itemPosition(threadId, itemId),
    itemPositionBySeq: (threadId, seq) => target.itemPositionBySeq(threadId, seq),
    hasItemsBefore: (threadId, seq) => target.hasItemsBefore(threadId, seq),
    activitySeqBefore: (threadId, input) => target.activitySeqBefore(threadId, input),
    turnsInSeqRange: (threadId, input) => target.turnsInSeqRange(threadId, input),
    turnOfSeq: (threadId, seq) => target.turnOfSeq(threadId, seq),
    eventPositionBySeq: (threadId, seq) => target.eventPositionBySeq(threadId, seq),
    messagesSpanning: (threadId, seq) => target.messagesSpanning(threadId, seq),
    latestSeqs: (threadId, ids) => target.latestSeqs(threadId, ids),
    firstBoundaryAfter: (threadId, seq) => target.firstBoundaryAfter(threadId, seq),
    latestRevertSeq: (threadId) => target.latestRevertSeq(threadId),
    turnByPrompt: (threadId, messageId) => target.turnByPrompt(threadId, messageId),
    keepsUserMessage: (threadId, messageId) => target.keepsUserMessage(threadId, messageId),
    search: (input) => target.search(input),
    // Before the file opens, every thread is catching up: it opens on the
    // loop's next turn, and its catch-up starts right after.
    coverage: (threadId, logSeq) =>
      opened
        ? target.coverage(threadId, logSeq)
        : Promise.resolve(closed || suspended ? "unavailable" : "catching-up"),
    beginCatchUpSweep: () => target.beginCatchUpSweep(),
    prompts: (threadId, input) => target.prompts(threadId, input),
    prompt: (threadId, messageId) => target.prompt(threadId, messageId),
    stop: async (): Promise<void> => {
      // Like `close`: an index opened after this is closed on arrival.
      closed = true;
      await target.stop();
    },
    close: (): void => {
      closed = true;
      target.close();
    }
  };
}

/**
 * §3.3: "archived and deleted threads are settled, never continued".
 *
 * The daemon's `deleteThread` is fire-and-forget over the socket, so a tab
 * closed while the host is **down** never gets a `thread.deleted` event — the
 * log alone cannot tell the difference between "closed" and "orphaned", and
 * resuming it spends tokens on a tab that no longer exists. The daemon's own
 * tab index is the authority, so the host reads it.
 *
 * An unreadable index answers `false`: never settle a live thread because a
 * file could not be read.
 */
async function isThreadClosedFor(appdir: string, threadId: string): Promise<boolean> {
  try {
    const raw = await readFile(sessionsIndexPath(appdir), "utf8");
    const sessions = parseSessionsConfig(JSON.parse(raw) as unknown);
    return !sessions.sessions.some(
      (session) => session.id === threadId && session.kind === "agent-chat"
    );
  } catch {
    return false;
  }
}

/**
 * The workspaces root every chat `cwd` lives under — `daemon.json`'s
 * `workspacesDir`, expanded. Read once at startup; `null` when the config
 * cannot be read, which leaves the guard open rather than breaking refreshes
 * on a host whose daemon config is missing.
 */
async function resolveWorkspacesRoot(
  appdir: string,
  homeDir: string,
  env: NodeJS.ProcessEnv
): Promise<string | null> {
  try {
    const raw = await readFile(daemonConfigPath(appdir), "utf8");
    const config = parseDaemonConfig(JSON.parse(raw) as unknown);
    const paths = resolveDaemonPaths({
      homeDir,
      platform: process.platform === "win32" ? "win32" : "linux",
      cwd: appdir,
      appdir,
      env: env as Record<string, string | undefined>
    });
    return resolvePath(expandVars(config.workspacesDir, paths.vars));
  } catch {
    return null;
  }
}

/**
 * §3.3: continuation is decided **per project** over a host-wide default that is
 * **on** (spec 2026-11-01 R1): a chat a restart left silently stopped — its
 * subagents killed, nothing waking it — is worse than one the continue prompt
 * tells to check before repeating anything that changes state.
 *
 * The host reads `app.json` itself through the config seam rather than being
 * handed the prefs by the daemon: the reconcile runs at boot, before any daemon
 * has spoken to it, so a pushed value would arrive too late to decide anything.
 * The file is read per pass (a reconcile is rare) and an unreadable or
 * unparseable one falls back to the schema's defaults — on.
 */
async function continuationEnabledFor(
  appdir: string,
  projectPath: string,
  env: NodeJS.ProcessEnv
): Promise<boolean> {
  if (env.ORQUESTER_AGENT_CONTINUE_AFTER_RESTART === "1") {
    return true;
  }
  try {
    const raw = await readFile(appConfigPath(appdir), "utf8");
    const config = parseAppConfig(JSON.parse(raw) as unknown);
    return continueThreadsForProject(config.agents, projectPath);
  } catch {
    return continueThreadsForProject(createDefaultAppConfig().agents, projectPath);
  }
}

/**
 * The idle-compaction mode of a chat on `home` (`resolveIdleCompaction`: its account's override,
 * else the default), read from `app.json` per call like {@link continuationEnabledFor}: the Claude
 * resume question is rare, and a change in Settings applies to the next one. An unreadable file
 * reads as the defaults.
 */
/**
 * The account a provider snapshot should describe: the agent's default managed account, which is
 * what a new chat launches with. Without one the probe keeps the host's own login. A host whose only
 * login is a managed account otherwise probed an empty system home and served "Not signed in" with
 * no models, so no chat could start.
 */
async function defaultProbeHome(appdir: string, adapter: AgentAdapterId): Promise<AccountHome | null> {
  const family = accountFamilyFor(adapter);
  if (family === null) return null;
  let accountId: string | null | undefined;
  try {
    accountId = parseAgentAccounts(JSON.parse(await readFile(agentAccountsFile(appdir), "utf8")) as unknown).defaults[family];
  } catch {
    return null;
  }
  if (!accountId) return null;
  return { kind: "account", accountId, path: join(daemonConfigDir(appdir), "agent-accounts", family, accountId, "home") };
}

async function idleCompactionModeFor(appdir: string, home: AccountHome): Promise<IdleCompactionMode> {
  const accountKey = home.kind === "account" && home.accountId ? home.accountId : SYSTEM_ACCOUNT_ID;
  try {
    const raw = await readFile(appConfigPath(appdir), "utf8");
    return resolveIdleCompaction(parseAppConfig(JSON.parse(raw) as unknown).agents, accountKey);
  } catch {
    return resolveIdleCompaction(createDefaultAppConfig().agents, accountKey);
  }
}

/**
 * `AgentPrefs.autoCompactLimits`, read off `app.json` at each call. A file that cannot be read (a
 * write under way) answers what the last read did: an unreadable file is not a changed limit, and
 * must not restart a chat.
 */
function autoCompactLimitsReader(
  appdir: string,
  logger: AdapterLogger
): (adapter: AgentAdapterId) => Promise<Readonly<Record<string, number>>> {
  let last = createDefaultAppConfig().agents;
  return async (adapter) => {
    try {
      last = parseAppConfig(JSON.parse(await readFile(appConfigPath(appdir), "utf8")) as unknown).agents;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") {
        logger.warn("agent-host: could not read the autocompact limits; keeping the last ones", error);
      }
    }
    return autoCompactLimitsFor(last, adapter);
  };
}

// ---------------------------------------------------------------------------
// Process entry
// ---------------------------------------------------------------------------

/** True when this module is the process entry rather than an import. */
const isProcessEntry = (): boolean => {
  const entry = process.argv[1];
  return typeof entry === "string" && entry.endsWith("agent-host/main.ts");
};

if (isProcessEntry()) {
  const { appdir } = parseHostArgs(process.argv.slice(2));
  startAgentHost({
    ...(appdir !== undefined ? { appdir } : {}),
    // An intentional stop ends the process: the daemon's exit grace waits on
    // the tmux session, which only ends when this command does.
    onStopped: () => process.exit(0),
    // boxes: box threads reach their box through the daemon hub's per-box relay socket.
    boxConnector: connectBoxRelay
  })
    .then((host) => {
      let stopping = false;
      const shutdown = (): void => {
        if (stopping) return;
        stopping = true;
        // The same 3 s hard-exit backstop the daemon uses: a stream that
        // refuses to drain must never stall the stop.
        //
        // Note what it costs. Provider children are children of THIS process
        // (the tmux pane's), not of the tmux server, so a backstop exit
        // orphans any child `stop()` had not reaped — and a `detached` one
        // (OpenCode's per-project server) escapes the process group entirely.
        // That is why the daemon must give the host a grace window before it
        // kills the host's tmux session, rather than assuming tmux owns them.
        const force = setTimeout(() => process.exit(0), 3_000);
        force.unref();
        void host
          .stop()
          .catch(() => undefined)
          .finally(() => {
            clearTimeout(force);
            process.exit(0);
          });
      };
      process.on("SIGINT", shutdown);
      process.on("SIGTERM", shutdown);
      return host.ready;
    })
    .catch((error: unknown) => {
      console.error("[agent-host] failed to start", error);
      process.exit(1);
    });
}
